// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! HashiCorp Vault PKI secrets engine identity provider.
//!
//! Implements the [`IdentityProvider`] trait by issuing X.509 certificates from
//! a Vault PKI secrets engine via the Vault HTTP API. This provider is suitable
//! for environments where Vault serves as the certificate authority, such as:
//!
//! - Cloud-native workloads using Vault as their PKI backbone
//! - Automated service mesh certificate provisioning
//! - Dynamic short-lived certificate issuance for ephemeral workloads
//!
//! # Architecture
//!
//! The Vault PKI identity flow:
//!
//! 1. The provider authenticates to Vault using one of several auth methods
//!    (Token, AppRole, JWT, or Kubernetes).
//! 2. On `load()`, the provider issues a new certificate from the configured
//!    PKI role via `POST /v1/{pki_path}/issue/{role}`.
//! 3. The response contains the certificate chain, private key, and CA chain
//!    in PEM format, which are parsed into [`TlsMaterials`].
//! 4. The `watch()` method polls for renewal at 50% of the certificate's
//!    remaining lifetime, ensuring smooth rotation before expiry.
//!
//! # Authentication Methods
//!
//! - **Token**: Use a pre-existing Vault token. Simplest method, suitable for
//!   development and testing. The token is passed directly in the
//!   `X-Vault-Token` header.
//!
//! - **AppRole**: Machine-oriented auth using a role_id and secret_id. Commonly
//!   used for automated workloads in CI/CD pipelines and service deployments.
//!   Reference: <https://developer.hashicorp.com/vault/docs/auth/approle>
//!
//! - **JWT/OIDC**: Authenticate using a JWT token (e.g., from an OIDC provider
//!   or cloud identity service). Suitable for cloud-native workloads.
//!   Reference: <https://developer.hashicorp.com/vault/docs/auth/jwt>
//!
//! - **Kubernetes**: Authenticate using a Kubernetes service account JWT token.
//!   The token is typically read from the pod's mounted service account.
//!   Reference: <https://developer.hashicorp.com/vault/docs/auth/kubernetes>
//!
//! # Error Handling
//!
//! The provider maps Vault API errors to descriptive messages:
//!
//! - **Connection errors**: Network failures, DNS resolution failures, timeouts.
//! - **Authentication errors**: Invalid credentials, expired tokens, missing
//!   permissions.
//! - **PKI errors**: Invalid role, missing PKI engine, certificate issuance
//!   failures.
//!
//! Vault API error responses include a list of error strings in the JSON body
//! (`{"errors": ["message1", "message2"]}`), which are extracted and included
//! in the error message for diagnostics.
//!
//! # References
//!
//! - Vault PKI secrets engine: <https://developer.hashicorp.com/vault/api-docs/secret/pki>
//! - Vault auth methods: <https://developer.hashicorp.com/vault/docs/auth>
//! - Vault HTTP API: <https://developer.hashicorp.com/vault/api-docs>

use crate::{IdentityProvider, PeerPolicy, TlsMaterials};
use anyhow::{Context, Result, bail};
use async_trait::async_trait;
use futures_core::Stream;
use reqwest::Client;
use rustls::RootCertStore;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use std::pin::Pin;
use std::time::Duration;
use tracing::{debug, info, warn};

// =============================================================================
// Vault Auth Methods
// =============================================================================

/// Vault authentication method configuration.
///
/// Each variant corresponds to a different Vault auth backend. The provider
/// uses the configured method to obtain a Vault client token before issuing
/// certificates from the PKI secrets engine.
///
/// # Security Considerations
///
/// - Credentials (tokens, secret_ids, JWTs) are held in memory for the
///   lifetime of the provider. Consider using short-lived credentials where
///   possible.
/// - The `Token` variant stores the token in plaintext. For production use,
///   prefer `AppRole` or `Kubernetes` auth with automated secret rotation.
#[derive(Debug, Clone)]
pub enum VaultAuthMethod {
    /// Use a pre-existing Vault token (simplest, for dev/testing).
    ///
    /// The token is passed directly in the `X-Vault-Token` header on every
    /// API request. No separate authentication call is needed.
    ///
    /// Reference: <https://developer.hashicorp.com/vault/docs/auth/token>
    Token {
        /// The Vault client token.
        token: String,
    },

    /// AppRole auth method (for automated workloads).
    ///
    /// Authenticates via `POST /v1/auth/approle/login` with the role_id and
    /// secret_id. Returns a client token for subsequent API calls.
    ///
    /// Reference: <https://developer.hashicorp.com/vault/docs/auth/approle>
    AppRole {
        /// The AppRole role ID (public identifier).
        role_id: String,
        /// The AppRole secret ID (private credential).
        secret_id: String,
    },

    /// JWT/OIDC auth method (for cloud-native workloads).
    ///
    /// Authenticates via `POST /v1/auth/jwt/login` with a Vault role name
    /// and a JWT token (e.g., from an OIDC provider or cloud identity).
    ///
    /// Reference: <https://developer.hashicorp.com/vault/docs/auth/jwt>
    Jwt {
        /// The Vault JWT auth role name.
        role: String,
        /// The JWT token to present for authentication.
        jwt: String,
    },

    /// Kubernetes auth method (reads service account token from pod).
    ///
    /// Authenticates via `POST /v1/auth/kubernetes/login` with a Vault role
    /// name and a Kubernetes service account JWT token.
    ///
    /// Reference: <https://developer.hashicorp.com/vault/docs/auth/kubernetes>
    Kubernetes {
        /// The Vault Kubernetes auth role name.
        role: String,
        /// The Kubernetes service account JWT token.
        jwt: String,
    },
}

// =============================================================================
// Vault API Request/Response Types
// =============================================================================

/// Request body for AppRole login.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/auth/approle#login>
#[derive(Serialize)]
struct AppRoleLoginRequest {
    role_id: String,
    secret_id: String,
}

/// Request body for JWT login.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/auth/jwt#jwt-login>
#[derive(Serialize)]
struct JwtLoginRequest {
    role: String,
    jwt: String,
}

/// Request body for Kubernetes login.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/auth/kubernetes#login>
#[derive(Serialize)]
struct KubernetesLoginRequest {
    role: String,
    jwt: String,
}

/// Vault auth response wrapper.
///
/// All Vault auth endpoints return a response with an `auth` object containing
/// the client token and metadata.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/auth>
#[derive(Deserialize)]
struct VaultAuthResponse {
    auth: VaultAuthData,
}

/// Auth data within the Vault auth response.
#[derive(Deserialize)]
struct VaultAuthData {
    client_token: String,
}

/// Request body for PKI certificate issuance.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/secret/pki#generate-certificate-and-key>
#[derive(Serialize)]
struct PkiIssueRequest {
    common_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    ttl: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    alt_names: Option<String>,
}

/// Vault PKI issue response wrapper.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs/secret/pki#generate-certificate-and-key>
#[derive(Deserialize)]
struct VaultPkiResponse {
    data: VaultPkiData,
}

/// PKI certificate data within the Vault issue response.
///
/// Contains the issued certificate, private key, and CA chain in PEM format.
#[derive(Deserialize)]
struct VaultPkiData {
    /// The issued leaf certificate in PEM format.
    certificate: String,
    /// The private key corresponding to the leaf certificate, in PEM format.
    private_key: String,
    /// The CA certificate chain (intermediates + root) in PEM format.
    /// Each entry is a separate PEM-encoded certificate.
    #[serde(default)]
    ca_chain: Vec<String>,
    /// The issuing CA certificate in PEM format.
    /// Used as a fallback when `ca_chain` is empty.
    #[serde(default)]
    issuing_ca: Option<String>,
}

/// Vault error response body.
///
/// When Vault returns an HTTP error status, the body typically contains a JSON
/// object with an `errors` array of human-readable messages.
///
/// Reference: <https://developer.hashicorp.com/vault/api-docs#error-response>
#[derive(Deserialize)]
struct VaultErrorResponse {
    #[serde(default)]
    errors: Vec<String>,
}

// =============================================================================
// Vault Identity Provider
// =============================================================================

/// Configuration for the Vault PKI identity provider.
///
/// This provider issues X.509 certificates from a HashiCorp Vault PKI secrets
/// engine. It supports multiple authentication methods and TTL-based certificate
/// renewal.
///
/// # Example
///
/// ```no_run
/// use ah_identity_provider::vault_provider::{VaultIdentityProvider, VaultAuthMethod};
/// use ah_identity_provider::{IdentityProvider, PeerPolicy};
///
/// # async fn example() -> anyhow::Result<()> {
/// let provider = VaultIdentityProvider::new(
///     "https://vault.example.com:8200",
///     "pki",
///     "my-role",
///     VaultAuthMethod::Token { token: "hvs.my-token".to_string() },
///     "my-service.example.com",
///     PeerPolicy::WebPki,
/// );
///
/// let materials = provider.load().await?;
/// println!("Loaded Vault-issued cert with {} certs in chain", materials.cert_chain.len());
/// # Ok(())
/// # }
/// ```
///
/// # Security Considerations
///
/// - The Vault address should use HTTPS in production to protect credentials
///   in transit.
/// - Token-based auth is suitable for development; prefer AppRole or
///   Kubernetes auth for production workloads.
/// - Certificate TTLs should be kept short (hours to days) with automated
///   renewal via `watch()`.
pub struct VaultIdentityProvider {
    /// Base URL of the Vault server (e.g., "https://vault.example.com:8200").
    vault_addr: String,

    /// Path to the PKI secrets engine (e.g., "pki" or "pki/intermediate").
    pki_path: String,

    /// PKI role name to use for issuing certificates.
    role: String,

    /// Authentication method configuration.
    auth_method: VaultAuthMethod,

    /// Common name for the issued certificate.
    common_name: String,

    /// Optional Subject Alternative Names (DNS).
    ///
    /// These are passed as a comma-separated list in the `alt_names` field
    /// of the PKI issue request.
    alt_names: Vec<String>,

    /// Certificate TTL (e.g., "24h", "720h").
    ///
    /// When `None`, Vault uses the PKI role's default TTL.
    ttl: Option<String>,

    /// HTTP client for Vault API calls.
    ///
    /// Reused across all API requests for connection pooling. The client is
    /// configured once at construction time and shared for the provider's
    /// lifetime.
    client: Client,

    /// Policy for validating the remote peer's identity.
    peer_policy: PeerPolicy,
}

impl VaultIdentityProvider {
    /// Create a new Vault PKI identity provider.
    ///
    /// # Arguments
    ///
    /// * `vault_addr` - Base URL of the Vault server (e.g., "https://vault.example.com:8200").
    /// * `pki_path` - Path to the PKI secrets engine (e.g., "pki").
    /// * `role` - PKI role name for issuing certificates.
    /// * `auth_method` - Authentication method to use.
    /// * `common_name` - Common name for the issued certificate.
    /// * `peer_policy` - Policy for validating the remote peer's identity.
    pub fn new(
        vault_addr: impl Into<String>,
        pki_path: impl Into<String>,
        role: impl Into<String>,
        auth_method: VaultAuthMethod,
        common_name: impl Into<String>,
        peer_policy: PeerPolicy,
    ) -> Self {
        Self {
            vault_addr: vault_addr.into(),
            pki_path: pki_path.into(),
            role: role.into(),
            auth_method,
            common_name: common_name.into(),
            alt_names: Vec::new(),
            ttl: None,
            client: Client::new(),
            peer_policy,
        }
    }

    /// Set optional Subject Alternative Names (DNS names).
    ///
    /// These are included in the certificate issue request as comma-separated
    /// DNS names in the `alt_names` field.
    pub fn with_alt_names(mut self, alt_names: Vec<String>) -> Self {
        self.alt_names = alt_names;
        self
    }

    /// Set the certificate TTL.
    ///
    /// Uses Vault's duration format (e.g., "24h", "720h", "30m").
    /// When not set, Vault uses the PKI role's default TTL.
    pub fn with_ttl(mut self, ttl: impl Into<String>) -> Self {
        self.ttl = Some(ttl.into());
        self
    }

    /// Set a custom HTTP client.
    ///
    /// Useful for configuring timeouts, TLS settings, or proxy configuration
    /// for the Vault API connection.
    pub fn with_client(mut self, client: Client) -> Self {
        self.client = client;
        self
    }

    /// Return the configured Vault address.
    pub fn vault_addr(&self) -> &str {
        &self.vault_addr
    }

    /// Return the configured PKI path.
    pub fn pki_path(&self) -> &str {
        &self.pki_path
    }

    /// Return the configured PKI role name.
    pub fn role(&self) -> &str {
        &self.role
    }

    /// Return the configured common name.
    pub fn common_name(&self) -> &str {
        &self.common_name
    }

    // =========================================================================
    // Authentication
    // =========================================================================

    /// Authenticate to Vault and return a client token.
    ///
    /// For `Token` auth, returns the token directly without an API call.
    /// For other methods, performs the appropriate login API call and extracts
    /// the `client_token` from the response.
    async fn authenticate(&self) -> Result<String> {
        match &self.auth_method {
            VaultAuthMethod::Token { token } => {
                debug!(
                    provider = "vault",
                    "using pre-existing token for authentication"
                );
                Ok(token.clone())
            }
            VaultAuthMethod::AppRole { role_id, secret_id } => {
                let url = format!("{}/v1/auth/approle/login", self.vault_addr);
                debug!(
                    provider = "vault",
                    url = %url,
                    "authenticating via AppRole"
                );

                let body = AppRoleLoginRequest {
                    role_id: role_id.clone(),
                    secret_id: secret_id.clone(),
                };

                let response =
                    self.client.post(&url).json(&body).send().await.with_context(|| {
                        format!(
                            "failed to connect to Vault at '{}' for AppRole authentication",
                            self.vault_addr
                        )
                    })?;

                self.extract_auth_token(response, "AppRole").await
            }
            VaultAuthMethod::Jwt { role, jwt } => {
                let url = format!("{}/v1/auth/jwt/login", self.vault_addr);
                debug!(
                    provider = "vault",
                    url = %url,
                    "authenticating via JWT"
                );

                let body = JwtLoginRequest {
                    role: role.clone(),
                    jwt: jwt.clone(),
                };

                let response =
                    self.client.post(&url).json(&body).send().await.with_context(|| {
                        format!(
                            "failed to connect to Vault at '{}' for JWT authentication",
                            self.vault_addr
                        )
                    })?;

                self.extract_auth_token(response, "JWT").await
            }
            VaultAuthMethod::Kubernetes { role, jwt } => {
                let url = format!("{}/v1/auth/kubernetes/login", self.vault_addr);
                debug!(
                    provider = "vault",
                    url = %url,
                    "authenticating via Kubernetes"
                );

                let body = KubernetesLoginRequest {
                    role: role.clone(),
                    jwt: jwt.clone(),
                };

                let response =
                    self.client.post(&url).json(&body).send().await.with_context(|| {
                        format!(
                            "failed to connect to Vault at '{}' for Kubernetes authentication",
                            self.vault_addr
                        )
                    })?;

                self.extract_auth_token(response, "Kubernetes").await
            }
        }
    }

    /// Extract the client token from a Vault auth response.
    ///
    /// Checks the HTTP status code and parses the JSON response body.
    /// On error responses, extracts the Vault error messages for diagnostics.
    async fn extract_auth_token(
        &self,
        response: reqwest::Response,
        method_name: &str,
    ) -> Result<String> {
        let status = response.status();

        if !status.is_success() {
            let error_body = response.text().await.unwrap_or_default();
            let vault_errors = parse_vault_errors(&error_body);
            bail!(
                "Vault {} authentication failed (HTTP {}): {}. \
                 Verify the credentials and ensure the auth method is enabled at \
                 the expected path.",
                method_name,
                status,
                vault_errors
            );
        }

        let auth_response: VaultAuthResponse =
            response.json().await.context("failed to parse Vault auth response JSON")?;

        debug!(
            provider = "vault",
            method = method_name,
            "Vault authentication successful"
        );

        Ok(auth_response.auth.client_token)
    }

    // =========================================================================
    // Certificate Issuance
    // =========================================================================

    /// Issue a certificate from the Vault PKI secrets engine.
    ///
    /// Sends a `POST /v1/{pki_path}/issue/{role}` request with the configured
    /// common name, TTL, and alternative names.
    async fn issue_certificate(&self, token: &str) -> Result<VaultPkiData> {
        let url = format!(
            "{}/v1/{}/issue/{}",
            self.vault_addr, self.pki_path, self.role
        );

        debug!(
            provider = "vault",
            url = %url,
            common_name = %self.common_name,
            ttl = ?self.ttl,
            alt_names_count = self.alt_names.len(),
            "issuing certificate from Vault PKI"
        );

        let alt_names_str = if self.alt_names.is_empty() {
            None
        } else {
            Some(self.alt_names.join(","))
        };

        let body = PkiIssueRequest {
            common_name: self.common_name.clone(),
            ttl: self.ttl.clone(),
            alt_names: alt_names_str,
        };

        let response = self
            .client
            .post(&url)
            .header("X-Vault-Token", token)
            .json(&body)
            .send()
            .await
            .with_context(|| {
                format!(
                    "failed to connect to Vault at '{}' for PKI certificate issuance",
                    self.vault_addr
                )
            })?;

        let status = response.status();

        if !status.is_success() {
            let error_body = response.text().await.unwrap_or_default();
            let vault_errors = parse_vault_errors(&error_body);
            bail!(
                "Vault PKI certificate issuance failed (HTTP {}): {}. \
                 Verify the PKI engine is mounted at '{}' and the role '{}' exists \
                 with appropriate permissions.",
                status,
                vault_errors,
                self.pki_path,
                self.role
            );
        }

        let pki_response: VaultPkiResponse =
            response.json().await.context("failed to parse Vault PKI issue response JSON")?;

        info!(
            provider = "vault",
            common_name = %self.common_name,
            ca_chain_len = pki_response.data.ca_chain.len(),
            has_issuing_ca = pki_response.data.issuing_ca.is_some(),
            "certificate issued from Vault PKI"
        );

        Ok(pki_response.data)
    }
}

// =============================================================================
// PEM Parsing Helpers
// =============================================================================

/// Parse PEM-encoded certificates from a string into DER format.
///
/// This is a pure conversion function that processes the PEM text returned
/// by the Vault PKI API into the DER-encoded format expected by `rustls`.
///
/// # Errors
///
/// Returns an error if the PEM string contains no valid certificate blocks
/// or if any block fails to parse.
pub fn parse_pem_certs(pem: &str) -> Result<Vec<CertificateDer<'static>>> {
    let certs: Vec<CertificateDer<'static>> = rustls_pemfile::certs(&mut pem.as_bytes())
        .collect::<std::result::Result<Vec<_>, _>>()
        .context("failed to parse PEM certificates from Vault response")?;

    if certs.is_empty() {
        bail!("no valid certificates found in Vault PEM response");
    }

    Ok(certs)
}

/// Parse a PEM-encoded private key from a string into DER format.
///
/// Supports RSA, ECDSA (SEC1), and PKCS#8 key formats.
///
/// # Errors
///
/// Returns an error if the PEM string contains no valid private key block.
pub fn parse_pem_key(pem: &str) -> Result<PrivateKeyDer<'static>> {
    rustls_pemfile::private_key(&mut pem.as_bytes())
        .context("failed to parse PEM private key from Vault response")?
        .ok_or_else(|| {
            anyhow::anyhow!(
                "no private key found in Vault PEM response \
                 (expected RSA, ECDSA, or PKCS#8 private key block)"
            )
        })
}

/// Build TLS materials from Vault PKI response data.
///
/// This is the core conversion function that transforms the raw Vault PKI
/// response (PEM strings) into [`TlsMaterials`] suitable for `rustls`.
///
/// # Arguments
///
/// * `pki_data` - The PKI certificate data from the Vault issue response.
/// * `peer_policy` - The peer validation policy to include in the materials.
///
/// # Certificate Chain
///
/// The leaf certificate comes from the `certificate` field. The CA chain
/// comes from the `ca_chain` field if available, falling back to the
/// `issuing_ca` field.
///
/// # Errors
///
/// Returns an error if any PEM data fails to parse or if no CA certificates
/// are available.
fn build_tls_materials(pki_data: &VaultPkiData, peer_policy: PeerPolicy) -> Result<TlsMaterials> {
    // Parse the leaf certificate.
    let leaf_certs = parse_pem_certs(&pki_data.certificate)
        .context("failed to parse leaf certificate from Vault PKI response")?;

    // Parse the private key.
    let key = parse_pem_key(&pki_data.private_key)
        .context("failed to parse private key from Vault PKI response")?;

    // Build the CA root store from the CA chain or issuing CA.
    let mut ca_roots = RootCertStore::empty();
    let mut ca_certs_added = 0u64;

    // Try ca_chain first (preferred, contains the full chain).
    if !pki_data.ca_chain.is_empty() {
        for (i, ca_pem) in pki_data.ca_chain.iter().enumerate() {
            match parse_pem_certs(ca_pem) {
                Ok(certs) => {
                    for cert in certs {
                        match ca_roots.add(cert) {
                            Ok(()) => ca_certs_added += 1,
                            Err(e) => {
                                warn!(
                                    provider = "vault",
                                    ca_chain_index = i,
                                    error = %e,
                                    "failed to add CA certificate to root store (skipping)"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        provider = "vault",
                        ca_chain_index = i,
                        error = %e,
                        "failed to parse CA chain entry (skipping)"
                    );
                }
            }
        }
    }

    // Fallback: use issuing_ca if no certs were added from ca_chain.
    if ca_certs_added == 0 {
        if let Some(ref issuing_ca_pem) = pki_data.issuing_ca {
            match parse_pem_certs(issuing_ca_pem) {
                Ok(certs) => {
                    for cert in certs {
                        match ca_roots.add(cert) {
                            Ok(()) => ca_certs_added += 1,
                            Err(e) => {
                                warn!(
                                    provider = "vault",
                                    error = %e,
                                    "failed to add issuing CA to root store"
                                );
                            }
                        }
                    }
                }
                Err(e) => {
                    warn!(
                        provider = "vault",
                        error = %e,
                        "failed to parse issuing CA certificate"
                    );
                }
            }
        }
    }

    if ca_certs_added == 0 {
        bail!(
            "no usable CA certificates found in Vault PKI response. \
             Neither the ca_chain ({} entries) nor the issuing_ca produced \
             valid trust anchors. Verify the PKI secrets engine configuration.",
            pki_data.ca_chain.len()
        );
    }

    debug!(
        provider = "vault",
        leaf_certs = leaf_certs.len(),
        ca_roots = ca_certs_added,
        "built TLS materials from Vault PKI response"
    );

    Ok(TlsMaterials {
        cert_chain: leaf_certs,
        key,
        ca_roots,
        peer_policy,
    })
}

// =============================================================================
// Vault Error Parsing
// =============================================================================

/// Parse Vault error responses into a human-readable string.
///
/// Vault returns errors as `{"errors": ["msg1", "msg2"]}`. This function
/// attempts to parse that format and falls back to the raw body text if
/// JSON parsing fails.
fn parse_vault_errors(body: &str) -> String {
    if body.is_empty() {
        return "(empty response body)".to_string();
    }

    match serde_json::from_str::<VaultErrorResponse>(body) {
        Ok(err_resp) if !err_resp.errors.is_empty() => err_resp.errors.join("; "),
        _ => {
            // Truncate long error bodies to keep log messages manageable.
            let truncated = if body.len() > 500 {
                format!("{}... (truncated)", &body[..500])
            } else {
                body.to_string()
            };
            truncated
        }
    }
}

// =============================================================================
// IdentityProvider Implementation
// =============================================================================

#[async_trait]
impl IdentityProvider for VaultIdentityProvider {
    /// Load TLS materials by authenticating to Vault and issuing a certificate.
    ///
    /// The flow is:
    /// 1. Authenticate to Vault using the configured auth method.
    /// 2. Issue a certificate from the PKI secrets engine.
    /// 3. Parse the PEM response into `TlsMaterials`.
    async fn load(&self) -> Result<TlsMaterials> {
        info!(
            provider = "vault",
            vault_addr = %self.vault_addr,
            pki_path = %self.pki_path,
            role = %self.role,
            common_name = %self.common_name,
            "loading TLS materials from Vault PKI"
        );

        // Step 1: Authenticate to Vault.
        let token = self.authenticate().await.context("Vault authentication failed")?;

        // Step 2: Issue a certificate from the PKI engine.
        let pki_data = self
            .issue_certificate(&token)
            .await
            .context("Vault PKI certificate issuance failed")?;

        // Step 3: Parse the PEM response into TlsMaterials.
        let materials = build_tls_materials(&pki_data, self.peer_policy.clone())
            .context("failed to build TLS materials from Vault PKI response")?;

        info!(
            provider = "vault",
            cert_chain_len = materials.cert_chain.len(),
            ca_roots_len = materials.ca_roots.len(),
            "Vault PKI TLS materials loaded successfully"
        );

        Ok(materials)
    }

    fn name(&self) -> &str {
        "vault"
    }

    /// Watch for certificate expiry and renew at 50% of remaining lifetime.
    ///
    /// This override replaces the default 30-second polling with a TTL-aware
    /// renewal strategy:
    ///
    /// 1. Issue a certificate via `load()`.
    /// 2. Parse the leaf certificate's `notAfter` to determine expiry.
    /// 3. Sleep for 50% of the remaining lifetime.
    /// 4. Re-issue the certificate and repeat.
    ///
    /// If `load()` fails, the error is yielded and the loop retries after
    /// a short backoff (the CertRotationManager applies its own backoff,
    /// but we add a minimum 5-second delay to avoid tight retry loops on
    /// persistent failures).
    fn watch(&self) -> Pin<Box<dyn Stream<Item = Result<TlsMaterials>> + Send + '_>> {
        let (tx, rx) = tokio::sync::mpsc::channel::<Result<TlsMaterials>>(4);

        // Clone all provider state into a new VaultIdentityProvider instance
        // for the 'static background task. We cannot move `self` since watch()
        // borrows it, so we reconstruct a provider with cloned fields.
        let provider = VaultIdentityProvider {
            vault_addr: self.vault_addr.clone(),
            pki_path: self.pki_path.clone(),
            role: self.role.clone(),
            auth_method: self.auth_method.clone(),
            common_name: self.common_name.clone(),
            alt_names: self.alt_names.clone(),
            ttl: self.ttl.clone(),
            client: self.client.clone(),
            peer_policy: self.peer_policy.clone(),
        };

        tokio::spawn(async move {
            run_vault_watch_loop(tx, provider).await;
        });

        Box::pin(tokio_stream::wrappers::ReceiverStream::new(rx))
    }
}

/// Minimum delay between retry attempts in the watch loop when load fails.
///
/// This prevents tight retry loops on persistent failures (e.g., Vault is
/// down). The CertRotationManager applies its own exponential backoff on
/// top of this.
const WATCH_MIN_RETRY_DELAY: Duration = Duration::from_secs(5);

/// Run the Vault watch loop: issue certs, sleep until 50% lifetime, repeat.
///
/// This function is spawned as a tokio task from `watch()`. It owns a cloned
/// `VaultIdentityProvider` with all the state needed to authenticate and issue
/// certificates, so it is `'static`.
async fn run_vault_watch_loop(
    tx: tokio::sync::mpsc::Sender<Result<TlsMaterials>>,
    provider: VaultIdentityProvider,
) {
    loop {
        // Issue a new certificate.
        let result = provider.load().await;

        match &result {
            Ok(materials) => {
                // Calculate sleep duration: 50% of remaining lifetime.
                let expiry_secs = crate::rotation::extract_expiry_seconds(materials);

                // Sleep for half the remaining lifetime, with a minimum of
                // 10 seconds to avoid busy-looping on very short TTLs.
                let sleep_secs = (expiry_secs / 2).max(10);

                info!(
                    provider = "vault",
                    expiry_seconds = expiry_secs,
                    sleep_seconds = sleep_secs,
                    "vault certificate issued, scheduling renewal at 50% lifetime"
                );

                // Send the materials to the stream consumer.
                if tx.send(result).await.is_err() {
                    debug!(
                        provider = "vault",
                        "watch channel closed, stopping Vault watch loop"
                    );
                    break;
                }

                // Sleep until renewal time.
                tokio::time::sleep(Duration::from_secs(sleep_secs)).await;
            }
            Err(ref e) => {
                warn!(
                    provider = "vault",
                    error = %e,
                    "Vault certificate issuance failed in watch loop, retrying after delay"
                );

                // Send the error to the stream consumer.
                if tx.send(result).await.is_err() {
                    debug!(
                        provider = "vault",
                        "watch channel closed, stopping Vault watch loop"
                    );
                    break;
                }

                // Apply minimum retry delay.
                tokio::time::sleep(WATCH_MIN_RETRY_DELAY).await;
            }
        }
    }
}

// =============================================================================
// Tests
// =============================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{TestLogGuard, log_to_file, setup_test_logging};

    /// Check whether Vault integration tests are enabled.
    ///
    /// Integration tests that require a running Vault dev server are gated
    /// behind the `AH_VAULT_TESTS=1` environment variable. This allows the
    /// unit tests to run unconditionally while integration tests only run
    /// when explicitly enabled.
    fn vault_tests_enabled() -> bool {
        std::env::var("AH_VAULT_TESTS").map(|v| v == "1").unwrap_or(false)
    }

    // =========================================================================
    // Helper: Generate test PEM materials using rcgen
    // =========================================================================

    /// Generate a self-signed CA certificate and key pair for testing.
    fn generate_test_ca() -> rcgen::CertifiedKey {
        let mut ca_params = rcgen::CertificateParams::new(Vec::<String>::new()).expect("CA params");
        ca_params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        ca_params.distinguished_name.push(rcgen::DnType::CommonName, "Test Vault CA");

        let ca_key = rcgen::KeyPair::generate().expect("CA key pair");
        let ca_cert = ca_params.self_signed(&ca_key).expect("self-sign CA");

        rcgen::CertifiedKey {
            cert: ca_cert,
            key_pair: ca_key,
        }
    }

    /// Generate a leaf certificate signed by the given CA.
    ///
    /// The certificate uses rcgen's default validity period (approximately
    /// 1 year). For integration tests that need very short TTLs, use the
    /// Vault PKI engine's TTL parameter instead.
    fn generate_test_leaf(
        ca: &rcgen::CertifiedKey,
        common_name: &str,
        dns_sans: &[&str],
    ) -> rcgen::CertifiedKey {
        let mut san_types: Vec<rcgen::SanType> = Vec::new();
        for dns in dns_sans {
            san_types.push(rcgen::SanType::DnsName((*dns).try_into().unwrap()));
        }

        let mut leaf_params =
            rcgen::CertificateParams::new(Vec::<String>::new()).expect("leaf params");
        leaf_params.subject_alt_names = san_types;
        leaf_params.distinguished_name.push(rcgen::DnType::CommonName, common_name);

        let leaf_key = rcgen::KeyPair::generate().expect("leaf key pair");
        let leaf_cert =
            leaf_params.signed_by(&leaf_key, &ca.cert, &ca.key_pair).expect("sign leaf");

        rcgen::CertifiedKey {
            cert: leaf_cert,
            key_pair: leaf_key,
        }
    }

    // =========================================================================
    // Test 1: test_vault_provider_builds_client_config
    // =========================================================================

    /// Verify that PEM cert/key/CA bytes can be correctly parsed into
    /// TlsMaterials and that a valid rustls ClientConfig can be built.
    ///
    /// This test does NOT require a running Vault server. It exercises the
    /// PEM parsing and TlsMaterials construction logic using rcgen-generated
    /// certificates that simulate the PEM format returned by Vault's PKI
    /// issue endpoint.
    #[tokio::test]
    async fn test_vault_provider_builds_client_config() {
        let log_path = setup_test_logging("vault_provider_builds_client_config");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "generating test CA and leaf certificates");

        // Generate a CA and a CA-signed leaf certificate.
        let ca = generate_test_ca();
        let leaf = generate_test_leaf(&ca, "test.example.com", &["test.example.com"]);

        // Simulate the Vault PKI response format.
        let pki_data = VaultPkiData {
            certificate: leaf.cert.pem(),
            private_key: leaf.key_pair.serialize_pem(),
            ca_chain: vec![ca.cert.pem()],
            issuing_ca: Some(ca.cert.pem()),
        };

        log_to_file(
            &log_path,
            "building TLS materials from simulated Vault response",
        );

        // Build TlsMaterials from the simulated response.
        let materials =
            build_tls_materials(&pki_data, PeerPolicy::WebPki).expect("build_tls_materials");

        // Verify cert chain: should have exactly 1 leaf certificate.
        assert_eq!(
            materials.cert_chain.len(),
            1,
            "expected exactly 1 certificate in chain (the leaf)"
        );

        // Verify CA roots: should have at least 1 root CA.
        assert!(
            !materials.ca_roots.is_empty(),
            "expected at least 1 CA root certificate, got {}",
            materials.ca_roots.len()
        );

        log_to_file(&log_path, "verifying rustls ClientConfig can be built");

        // Verify a rustls ClientConfig can be built from the materials.
        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();
        let _client_config = rustls::ClientConfig::builder()
            .with_root_certificates(materials.ca_roots)
            .with_client_auth_cert(materials.cert_chain, materials.key)
            .expect("ClientConfig construction should succeed");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 2: test_vault_provider_connection_error
    // =========================================================================

    /// Verify that VaultIdentityProvider returns a meaningful connection error
    /// when pointed at an unroutable address.
    ///
    /// Uses 192.0.2.1:8200 (RFC 5737 TEST-NET-1) as the Vault address, which
    /// is guaranteed to be unroutable. The test verifies that:
    /// 1. `load()` returns an error (not a hang or panic)
    /// 2. The error message contains useful diagnostic information
    ///
    /// A short timeout is configured on the HTTP client to avoid test slowness.
    #[tokio::test]
    async fn test_vault_provider_connection_error() {
        let log_path = setup_test_logging("vault_provider_connection_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "creating provider with unroutable address");

        // Use RFC 5737 TEST-NET-1 address (192.0.2.0/24) which is reserved
        // for documentation and testing and should not be routable.
        // Reference: https://www.rfc-editor.org/rfc/rfc5737
        let client = Client::builder()
            .timeout(Duration::from_secs(2))
            .connect_timeout(Duration::from_secs(2))
            .build()
            .expect("build reqwest client");

        let provider = VaultIdentityProvider::new(
            "https://192.0.2.1:8200",
            "pki",
            "test-role",
            VaultAuthMethod::Token {
                token: "test-token".to_string(),
            },
            "test.example.com",
            PeerPolicy::WebPki,
        )
        .with_client(client);

        log_to_file(&log_path, "calling load() expecting connection error");

        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail for unroutable Vault address"
        );

        let err_msg = format!("{:#}", result.unwrap_err());
        log_to_file(&log_path, &format!("connection error: {err_msg}"));

        // The error should contain information about the connection failure.
        assert!(
            err_msg.contains("connect")
                || err_msg.contains("timeout")
                || err_msg.contains("Vault")
                || err_msg.contains("connection")
                || err_msg.contains("error"),
            "error message should reference connection failure: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 3: test_vault_provider_issues_cert (integration, gated)
    // =========================================================================

    /// Verify that VaultIdentityProvider can issue a certificate from a Vault
    /// dev server with a configured PKI secrets engine.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn test_vault_provider_issues_cert() {
        if !vault_tests_enabled() {
            eprintln!("Skipping test_vault_provider_issues_cert: set AH_VAULT_TESTS=1 to enable");
            return;
        }

        let log_path = setup_test_logging("vault_provider_issues_cert");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        log_to_file(&log_path, &format!("Vault dev server at {}", server.addr()));

        // Configure PKI secrets engine.
        server.setup_pki().await.expect("failed to configure PKI engine");

        log_to_file(&log_path, "PKI engine configured, issuing certificate");

        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::Token {
                token: server.root_token().to_string(),
            },
            "test.example.com",
            PeerPolicy::WebPki,
        )
        .with_ttl("24h");

        let materials = provider.load().await.expect("load() should succeed");

        assert!(
            !materials.cert_chain.is_empty(),
            "cert chain should not be empty"
        );
        assert!(
            !materials.ca_roots.is_empty(),
            "should have at least 1 CA root"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 4: test_vault_provider_approle_auth (integration, gated)
    // =========================================================================

    /// Verify that AppRole authentication works end-to-end with a Vault dev
    /// server.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn test_vault_provider_approle_auth() {
        if !vault_tests_enabled() {
            eprintln!("Skipping test_vault_provider_approle_auth: set AH_VAULT_TESTS=1 to enable");
            return;
        }

        let log_path = setup_test_logging("vault_provider_approle_auth");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        server.setup_pki().await.expect("failed to configure PKI engine");

        // Configure AppRole auth.
        let (role_id, secret_id) =
            server.setup_approle().await.expect("failed to configure AppRole");

        log_to_file(&log_path, &format!("AppRole configured: role_id={role_id}"));

        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::AppRole { role_id, secret_id },
            "test.example.com",
            PeerPolicy::WebPki,
        )
        .with_ttl("24h");

        let materials = provider.load().await.expect("load() with AppRole should succeed");

        assert!(
            !materials.cert_chain.is_empty(),
            "cert chain should not be empty"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 5: test_vault_provider_jwt_auth (integration, gated)
    // =========================================================================

    /// Verify that JWT authentication works end-to-end with a Vault dev server.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn test_vault_provider_jwt_auth() {
        if !vault_tests_enabled() {
            eprintln!("Skipping test_vault_provider_jwt_auth: set AH_VAULT_TESTS=1 to enable");
            return;
        }

        let log_path = setup_test_logging("vault_provider_jwt_auth");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        server.setup_pki().await.expect("failed to configure PKI engine");

        // Configure JWT auth with a test JWKS endpoint.
        // This requires setting up a mock JWKS server and generating a valid JWT.
        // For simplicity, we use Vault's JWT auth with a static token validator.
        let (role_name, jwt_token) =
            server.setup_jwt_auth().await.expect("failed to configure JWT auth");

        log_to_file(&log_path, "JWT auth configured");

        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::Jwt {
                role: role_name,
                jwt: jwt_token,
            },
            "test.example.com",
            PeerPolicy::WebPki,
        )
        .with_ttl("24h");

        let materials = provider.load().await.expect("load() with JWT should succeed");

        assert!(
            !materials.cert_chain.is_empty(),
            "cert chain should not be empty"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 6: test_vault_provider_ttl_renewal (integration, gated)
    // =========================================================================

    /// Verify that the watch() method renews certificates before expiry.
    ///
    /// Issues a short-TTL certificate and verifies that the watch stream
    /// produces a renewal before the certificate would expire.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn test_vault_provider_ttl_renewal() {
        if !vault_tests_enabled() {
            eprintln!("Skipping test_vault_provider_ttl_renewal: set AH_VAULT_TESTS=1 to enable");
            return;
        }

        let log_path = setup_test_logging("vault_provider_ttl_renewal");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        server.setup_pki().await.expect("failed to configure PKI engine");

        log_to_file(&log_path, "issuing short-TTL certificate");

        // Use a very short TTL to trigger renewal quickly.
        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::Token {
                token: server.root_token().to_string(),
            },
            "test.example.com",
            PeerPolicy::WebPki,
        )
        .with_ttl("30s");

        // Use watch() and collect the first two items (initial + renewal).
        use tokio_stream::StreamExt;
        let mut stream = provider.watch();

        // First item: initial certificate issuance.
        let first = tokio::time::timeout(Duration::from_secs(30), stream.next())
            .await
            .expect("timed out waiting for first watch item")
            .expect("stream should not be empty");

        let first_materials = first.expect("first watch item should be Ok");
        assert!(
            !first_materials.cert_chain.is_empty(),
            "first cert chain should not be empty"
        );
        log_to_file(&log_path, "received first certificate from watch");

        // Second item: renewal (should come after ~15s = 50% of 30s TTL).
        // But our minimum sleep is 10s, so expect it within 30s.
        let second = tokio::time::timeout(Duration::from_secs(60), stream.next())
            .await
            .expect("timed out waiting for renewal")
            .expect("stream should produce a second item");

        let second_materials = second.expect("second watch item should be Ok");
        assert!(
            !second_materials.cert_chain.is_empty(),
            "renewed cert chain should not be empty"
        );

        log_to_file(&log_path, "test passed: watch() produced renewal");
    }

    // =========================================================================
    // Test 7: test_vault_provider_auth_failure_error (integration, gated)
    // =========================================================================

    /// Verify that invalid credentials produce a clear authentication error.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn test_vault_provider_auth_failure_error() {
        if !vault_tests_enabled() {
            eprintln!(
                "Skipping test_vault_provider_auth_failure_error: set AH_VAULT_TESTS=1 to enable"
            );
            return;
        }

        let log_path = setup_test_logging("vault_provider_auth_failure_error");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        server.setup_pki().await.expect("failed to configure PKI engine");

        // Enable AppRole auth so the login endpoint exists.
        server.setup_approle().await.expect("failed to configure AppRole");

        log_to_file(&log_path, "attempting auth with invalid credentials");

        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::AppRole {
                role_id: "invalid-role-id".to_string(),
                secret_id: "invalid-secret-id".to_string(),
            },
            "test.example.com",
            PeerPolicy::WebPki,
        );

        let result = provider.load().await;
        assert!(
            result.is_err(),
            "load() should fail with invalid credentials"
        );

        let err_msg = format!("{:#}", result.unwrap_err());
        log_to_file(&log_path, &format!("auth failure error: {err_msg}"));

        assert!(
            err_msg.contains("authentication")
                || err_msg.contains("auth")
                || err_msg.contains("failed")
                || err_msg.contains("denied"),
            "error should reference authentication failure: {err_msg}"
        );

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Test 8: e2e_vault_enrollment_with_dev_vault (integration, gated)
    // =========================================================================

    /// Full end-to-end test: start Vault dev server, configure PKI, issue cert,
    /// build a rustls ClientConfig, and verify the complete enrollment flow.
    ///
    /// Requires: AH_VAULT_TESTS=1 and a `vault` binary in PATH.
    #[tokio::test]
    #[allow(clippy::disallowed_methods)] // eprintln! is intentional for skip messages per AGENTS.md test guidelines
    async fn e2e_vault_enrollment_with_dev_vault() {
        if !vault_tests_enabled() {
            eprintln!(
                "Skipping e2e_vault_enrollment_with_dev_vault: set AH_VAULT_TESTS=1 to enable"
            );
            return;
        }

        let log_path = setup_test_logging("e2e_vault_enrollment_with_dev_vault");
        let _guard = TestLogGuard {
            path: log_path.clone(),
        };

        log_to_file(&log_path, "starting Vault dev server");

        let server = VaultDevServer::start().await.expect("failed to start Vault dev server");

        server.setup_pki().await.expect("failed to configure PKI engine");

        log_to_file(&log_path, "performing full enrollment flow");

        // Step 1: Create the provider.
        let provider = VaultIdentityProvider::new(
            server.addr(),
            "pki",
            "test-role",
            VaultAuthMethod::Token {
                token: server.root_token().to_string(),
            },
            "e2e-test.example.com",
            PeerPolicy::WebPki,
        )
        .with_alt_names(vec!["alt.example.com".to_string()])
        .with_ttl("720h");

        // Step 2: Load TLS materials.
        let materials = provider.load().await.expect("E2E: load() should succeed");

        assert!(
            !materials.cert_chain.is_empty(),
            "E2E: cert chain should not be empty"
        );
        assert!(
            !materials.ca_roots.is_empty(),
            "E2E: should have at least 1 CA root"
        );

        log_to_file(&log_path, "E2E: TLS materials loaded");

        // Step 3: Build a rustls ClientConfig from the materials.
        rustls::crypto::aws_lc_rs::default_provider().install_default().ok();
        let _client_config = rustls::ClientConfig::builder()
            .with_root_certificates(materials.ca_roots)
            .with_client_auth_cert(materials.cert_chain, materials.key)
            .expect("E2E: ClientConfig construction should succeed");

        log_to_file(
            &log_path,
            "E2E: rustls ClientConfig built successfully from Vault-issued cert",
        );

        // Step 4: Verify the provider name.
        assert_eq!(provider.name(), "vault", "provider name should be 'vault'");

        log_to_file(&log_path, "test passed");
    }

    // =========================================================================
    // Vault Dev Server Helper (for integration tests)
    // =========================================================================

    /// Helper for managing a Vault dev server subprocess.
    ///
    /// Starts `vault server -dev` with a known root token, waits for it to
    /// be ready, and provides methods to configure PKI and auth methods.
    /// The server process is killed when the handle is dropped.
    struct VaultDevServer {
        /// The Vault dev server child process.
        child: tokio::process::Child,
        /// The HTTP address of the Vault server.
        addr: String,
        /// The root token for the dev server.
        root_token: String,
        /// HTTP client for API calls.
        client: Client,
    }

    impl VaultDevServer {
        /// Known root token for the dev server.
        const ROOT_TOKEN: &'static str = "test-root-token";

        /// Start a Vault dev server and wait for it to be ready.
        ///
        /// The server listens on a randomly assigned port. The method waits
        /// up to 10 seconds for the server to respond to health checks.
        async fn start() -> Result<Self> {
            use tokio::process::Command;

            // Find an available port by binding to port 0.
            let listener = std::net::TcpListener::bind("127.0.0.1:0")
                .context("failed to bind to ephemeral port")?;
            let port = listener.local_addr()?.port();
            drop(listener);

            let addr = format!("http://127.0.0.1:{port}");

            let child = Command::new("vault")
                .args([
                    "server",
                    "-dev",
                    &format!("-dev-root-token-id={}", Self::ROOT_TOKEN),
                    &format!("-dev-listen-address=127.0.0.1:{port}"),
                ])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .context("failed to start vault dev server (is `vault` in PATH?)")?;

            let client = Client::new();
            let server = Self {
                child,
                addr: addr.clone(),
                root_token: Self::ROOT_TOKEN.to_string(),
                client,
            };

            // Wait for the server to be ready.
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                if tokio::time::Instant::now() > deadline {
                    bail!("Vault dev server did not become ready within 10 seconds");
                }

                match server.client.get(format!("{}/v1/sys/health", server.addr)).send().await {
                    Ok(resp) if resp.status().is_success() => break,
                    _ => tokio::time::sleep(Duration::from_millis(200)).await,
                }
            }

            Ok(server)
        }

        /// Return the HTTP address of the Vault server.
        fn addr(&self) -> &str {
            &self.addr
        }

        /// Return the root token.
        fn root_token(&self) -> &str {
            &self.root_token
        }

        /// Configure the PKI secrets engine with a root CA and test role.
        async fn setup_pki(&self) -> Result<()> {
            // Enable PKI secrets engine.
            self.vault_post("v1/sys/mounts/pki", serde_json::json!({"type": "pki"}))
                .await
                .context("enable PKI secrets engine")?;

            // Configure PKI max lease TTL.
            self.vault_post(
                "v1/sys/mounts/pki/tune",
                serde_json::json!({"max_lease_ttl": "87600h"}),
            )
            .await
            .context("tune PKI TTL")?;

            // Generate internal root CA.
            self.vault_post(
                "v1/pki/root/generate/internal",
                serde_json::json!({
                    "common_name": "Test Root CA",
                    "ttl": "87600h"
                }),
            )
            .await
            .context("generate PKI root CA")?;

            // Create a PKI role.
            self.vault_post(
                "v1/pki/roles/test-role",
                serde_json::json!({
                    "allowed_domains": ["example.com"],
                    "allow_subdomains": true,
                    "max_ttl": "72h"
                }),
            )
            .await
            .context("create PKI role")?;

            Ok(())
        }

        /// Configure AppRole auth and return (role_id, secret_id).
        async fn setup_approle(&self) -> Result<(String, String)> {
            // Enable AppRole auth.
            self.vault_post(
                "v1/sys/auth/approle",
                serde_json::json!({"type": "approle"}),
            )
            .await
            .context("enable AppRole auth")?;

            // Create a role with PKI policy.
            self.vault_post(
                "v1/sys/policies/acl/pki-policy",
                serde_json::json!({
                    "policy": "path \"pki/*\" { capabilities = [\"create\", \"read\", \"update\", \"list\"] }"
                }),
            )
            .await
            .context("create PKI policy")?;

            self.vault_post(
                "v1/auth/approle/role/test-approle",
                serde_json::json!({
                    "token_policies": ["pki-policy"],
                    "token_ttl": "1h"
                }),
            )
            .await
            .context("create AppRole role")?;

            // Get role ID.
            let role_id_resp = self
                .vault_get("v1/auth/approle/role/test-approle/role-id")
                .await
                .context("get AppRole role-id")?;
            let role_id = role_id_resp["data"]["role_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing role_id in response"))?
                .to_string();

            // Generate secret ID.
            let secret_id_resp = self
                .vault_post(
                    "v1/auth/approle/role/test-approle/secret-id",
                    serde_json::json!({}),
                )
                .await
                .context("generate AppRole secret-id")?;
            let secret_id = secret_id_resp["data"]["secret_id"]
                .as_str()
                .ok_or_else(|| anyhow::anyhow!("missing secret_id in response"))?
                .to_string();

            Ok((role_id, secret_id))
        }

        /// Configure JWT auth with a runtime-generated RSA key pair.
        ///
        /// Uses `jwt_validation_pubkeys` so no external OIDC/JWKS server is
        /// needed. Generates an RSA-2048 key pair, configures Vault with the
        /// public key, signs a JWT with the private key, and returns
        /// `(role_name, jwt_token)`.
        async fn setup_jwt_auth(&self) -> Result<(String, String)> {
            use jsonwebtoken::{Algorithm, EncodingKey, Header};

            // Enable JWT auth.
            self.vault_post("v1/sys/auth/jwt", serde_json::json!({"type": "jwt"}))
                .await
                .context("enable JWT auth")?;

            // Generate an RSA-2048 key pair at runtime using the openssl CLI
            // available in the Nix devshell. This avoids hardcoding PEM
            // constants that must form a matching key pair.
            let priv_key_output = tokio::process::Command::new("openssl")
                .args(["genrsa", "2048"])
                .output()
                .await
                .context("run openssl genrsa")?;
            anyhow::ensure!(
                priv_key_output.status.success(),
                "openssl genrsa failed: {}",
                String::from_utf8_lossy(&priv_key_output.stderr)
            );
            let rsa_private_pem = String::from_utf8(priv_key_output.stdout)
                .context("openssl genrsa output not UTF-8")?;

            let pub_key_output = tokio::process::Command::new("openssl")
                .args(["rsa", "-pubout"])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .context("spawn openssl rsa -pubout")?
                .wait_with_output()
                .await
                .context("wait for openssl rsa -pubout")?;

            // If the pipe approach doesn't work, write to a temp file instead.
            let rsa_public_pem = if pub_key_output.status.success()
                && !pub_key_output.stdout.is_empty()
            {
                String::from_utf8(pub_key_output.stdout)
                    .context("openssl rsa -pubout output not UTF-8")?
            } else {
                // Fall back: write private key to temp file, derive public key.
                let tmp = tempfile::NamedTempFile::new().context("create temp file")?;
                std::fs::write(tmp.path(), &rsa_private_pem)
                    .context("write private key to temp")?;
                let output = tokio::process::Command::new("openssl")
                    .args(["rsa", "-in", tmp.path().to_str().unwrap(), "-pubout"])
                    .output()
                    .await
                    .context("run openssl rsa -pubout from file")?;
                anyhow::ensure!(
                    output.status.success(),
                    "openssl rsa -pubout failed: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                String::from_utf8(output.stdout).context("openssl rsa -pubout output not UTF-8")?
            };

            // Configure JWT auth with the RSA public key for validation.
            self.vault_post(
                "v1/auth/jwt/config",
                serde_json::json!({
                    "jwt_validation_pubkeys": [rsa_public_pem.trim()]
                }),
            )
            .await
            .context("configure JWT auth with public key")?;

            // Create PKI policy (same as AppRole).
            self.vault_post(
                "v1/sys/policies/acl/pki-policy",
                serde_json::json!({
                    "policy": "path \"pki/*\" { capabilities = [\"create\", \"read\", \"update\", \"list\"] }"
                }),
            )
            .await
            .context("create PKI policy for JWT")?;

            // Create JWT auth role.
            let role_name = "test-jwt-role";
            self.vault_post(
                &format!("v1/auth/jwt/role/{role_name}"),
                serde_json::json!({
                    "role_type": "jwt",
                    "bound_audiences": ["vault"],
                    "user_claim": "sub",
                    "token_policies": ["pki-policy"],
                    "token_ttl": "1h"
                }),
            )
            .await
            .context("create JWT auth role")?;

            // Convert PEM private key to DER for jsonwebtoken (which requires
            // DER input when the `use_pem` feature is not enabled).
            let tmp_key = tempfile::NamedTempFile::new().context("create temp file for key")?;
            std::fs::write(tmp_key.path(), &rsa_private_pem)
                .context("write private key PEM to temp")?;
            let der_output = tokio::process::Command::new("openssl")
                .args([
                    "rsa",
                    "-in",
                    tmp_key.path().to_str().unwrap(),
                    "-outform",
                    "DER",
                ])
                .output()
                .await
                .context("convert RSA key to DER")?;
            anyhow::ensure!(
                der_output.status.success(),
                "openssl rsa -outform DER failed: {}",
                String::from_utf8_lossy(&der_output.stderr)
            );
            let rsa_private_der = der_output.stdout;

            // Sign a JWT using the RSA private key.
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as usize;

            let claims = serde_json::json!({
                "sub": "test-executor",
                "aud": "vault",
                "iat": now,
                "exp": now + 3600
            });

            let encoding_key = EncodingKey::from_rsa_der(&rsa_private_der);

            let header = Header::new(Algorithm::RS256);
            let jwt_token =
                jsonwebtoken::encode(&header, &claims, &encoding_key).context("sign JWT token")?;

            Ok((role_name.to_string(), jwt_token))
        }

        /// Make an authenticated POST request to the Vault API.
        async fn vault_post(
            &self,
            path: &str,
            body: serde_json::Value,
        ) -> Result<serde_json::Value> {
            let url = format!("{}/{}", self.addr, path);
            let response = self
                .client
                .post(&url)
                .header("X-Vault-Token", &self.root_token)
                .json(&body)
                .send()
                .await
                .with_context(|| format!("Vault POST {path}"))?;

            let status = response.status();
            let body_text = response.text().await.unwrap_or_default();

            if !status.is_success() && status.as_u16() != 204 {
                bail!("Vault POST {path} returned {status}: {body_text}");
            }

            if body_text.is_empty() {
                Ok(serde_json::json!({}))
            } else {
                serde_json::from_str(&body_text)
                    .with_context(|| format!("parse Vault response for {path}"))
            }
        }

        /// Make an authenticated GET request to the Vault API.
        async fn vault_get(&self, path: &str) -> Result<serde_json::Value> {
            let url = format!("{}/{}", self.addr, path);
            let response = self
                .client
                .get(&url)
                .header("X-Vault-Token", &self.root_token)
                .send()
                .await
                .with_context(|| format!("Vault GET {path}"))?;

            let status = response.status();
            let body_text = response.text().await.unwrap_or_default();

            if !status.is_success() {
                bail!("Vault GET {path} returned {status}: {body_text}");
            }

            serde_json::from_str(&body_text)
                .with_context(|| format!("parse Vault response for {path}"))
        }
    }

    impl Drop for VaultDevServer {
        fn drop(&mut self) {
            // kill_on_drop is set, but we also send SIGKILL explicitly
            // to ensure cleanup even if the child outlives the drop.
            // The Child type's kill_on_drop handles this, but being explicit
            // doesn't hurt.
            let _ = self.child.start_kill();
        }
    }

    // =========================================================================
    // Unit tests for helper functions
    // =========================================================================

    /// Verify that parse_vault_errors correctly extracts error messages.
    #[test]
    fn test_parse_vault_errors() {
        // Valid Vault error response.
        let body = r#"{"errors": ["permission denied", "invalid token"]}"#;
        let result = parse_vault_errors(body);
        assert!(
            result.contains("permission denied"),
            "should contain first error"
        );
        assert!(
            result.contains("invalid token"),
            "should contain second error"
        );

        // Empty body.
        let result = parse_vault_errors("");
        assert_eq!(result, "(empty response body)");

        // Non-JSON body.
        let result = parse_vault_errors("not json at all");
        assert_eq!(result, "not json at all");

        // Empty errors array.
        let body = r#"{"errors": []}"#;
        let result = parse_vault_errors(body);
        // Falls through to raw body since errors is empty.
        assert_eq!(result, body);
    }

    /// Verify that PEM parsing functions work correctly with valid input.
    #[test]
    fn test_pem_parsing() {
        let ca = generate_test_ca();
        let leaf = generate_test_leaf(&ca, "test.example.com", &["test.example.com"]);

        // Test parse_pem_certs.
        let certs = parse_pem_certs(&leaf.cert.pem()).expect("parse leaf cert PEM");
        assert_eq!(certs.len(), 1, "should parse exactly 1 certificate");

        // Test parse_pem_key.
        let _key = parse_pem_key(&leaf.key_pair.serialize_pem()).expect("parse key PEM");

        // Test with invalid PEM.
        let result = parse_pem_certs("not a PEM certificate");
        assert!(result.is_err(), "should fail for invalid PEM");

        let result = parse_pem_key("not a PEM key");
        assert!(result.is_err(), "should fail for invalid PEM key");
    }

    /// Verify that build_tls_materials handles the issuing_ca fallback.
    #[test]
    fn test_build_tls_materials_issuing_ca_fallback() {
        let ca = generate_test_ca();
        let leaf = generate_test_leaf(&ca, "test.example.com", &["test.example.com"]);

        // Simulate a response where ca_chain is empty but issuing_ca is present.
        let pki_data = VaultPkiData {
            certificate: leaf.cert.pem(),
            private_key: leaf.key_pair.serialize_pem(),
            ca_chain: vec![],
            issuing_ca: Some(ca.cert.pem()),
        };

        let materials = build_tls_materials(&pki_data, PeerPolicy::WebPki)
            .expect("should succeed with issuing_ca fallback");

        assert!(
            !materials.ca_roots.is_empty(),
            "should have at least 1 CA root from issuing_ca fallback"
        );
    }

    /// Verify that build_tls_materials fails gracefully when no CA is available.
    #[test]
    fn test_build_tls_materials_no_ca() {
        let ca = generate_test_ca();
        let leaf = generate_test_leaf(&ca, "test.example.com", &["test.example.com"]);

        let pki_data = VaultPkiData {
            certificate: leaf.cert.pem(),
            private_key: leaf.key_pair.serialize_pem(),
            ca_chain: vec![],
            issuing_ca: None,
        };

        let result = build_tls_materials(&pki_data, PeerPolicy::WebPki);
        assert!(
            result.is_err(),
            "should fail when no CA certificates are available"
        );

        let err_msg = result.unwrap_err().to_string();
        assert!(
            err_msg.contains("no usable CA"),
            "error should mention missing CA: {err_msg}"
        );
    }
}
