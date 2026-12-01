// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `GET /api/v1/extensions/{name}/credential-status`: the state of each
//! credential an Extension declares, in the daemon's device vault
//! (`specs/REST-Service/API.md` §"Extensions"; operator decision R of
//! `specs/Department-SaaS-Connectors.md` §"WebUI Surface", milestone M6).
//!
//! The manifest is resolved in the same layered store as the catalog and
//! `--with`. Its `[[credentials]]` (role `session`) and then its
//! `[[executor_credentials]]` (role `executor`, the operator's ruling of
//! 2026-11-23 on M4's QuickBooks credential-card question) are matched to
//! the vault's service credentials as a launch, or the approved-call
//! executor, matches them: by the sealed `name` and the
//! declared `service` when the manifest declares one (operator decision H;
//! every connector credential does), by the sealed `name` alone otherwise.
//! Each is reported as sealed, missing, ambiguous or unknown, with the
//! secret-free OAuth facts and the hosts the egress broker would release it
//! to.
//!
//! Nothing here can return a secret: the vault is read through
//! [`crate::service_credential_status`], whose facts carry none.

use ah_domain_types::egress_host::{SealedCredentialShape, credential_release_hosts};
use ah_extensions::builtin::InstalledWithBuiltins;
use ah_extensions::schema::ExtensionManifest;
use ah_rest_api_contract::connector_catalog::{
    CredentialOAuthStatus, CredentialVaultState, DeclaredCredentialRole, DeclaredCredentialState,
    DeclaredCredentialStatus, ExtensionCredentialStatusResponse,
};
use axum::Json;
use axum::extract::{Path, State};

use crate::config::DeploymentMode;
use crate::error::{ServerError, ServerResult};
use crate::service_credential_status::{SealedServiceCredential, VaultFacts};
use crate::state::AppState;

/// The longest Extension name the endpoint looks up.
const MAX_EXTENSION_NAME_LEN: usize = 128;

/// Whether `name` can name an Extension: ASCII letters, digits, `.`, `_` and
/// `-`, not starting with `.`. It is joined to the installed store's roots,
/// so anything that could leave a root (`/`, `..`) is refused before that.
fn is_extension_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_EXTENSION_NAME_LEN
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The status of one matched vault entry: its service, its OAuth facts and,
/// for a connector, the hosts the broker would release it to.
fn sealed_status(
    declared: &ah_extensions::schema::Credential,
    role: DeclaredCredentialRole,
    entry: &SealedServiceCredential,
    manifest_hosts: Option<&[String]>,
    now_unix: u64,
) -> DeclaredCredentialStatus {
    let (shape, sealed_hosts) = match &entry.oauth {
        Some(oauth) => (
            SealedCredentialShape::OAuthBundle,
            &oauth.allowed_egress_hosts,
        ),
        None => (SealedCredentialShape::Static, &entry.allowed_egress_hosts),
    };
    DeclaredCredentialStatus {
        name: declared.name.clone(),
        role,
        kind: declared.kind.as_str().to_string(),
        state: DeclaredCredentialState::Sealed,
        service: Some(entry.service.clone()),
        oauth: entry.oauth.as_ref().map(|oauth| CredentialOAuthStatus {
            expires_at: oauth.expires_at,
            expired: oauth.expires_at.is_some_and(|at| at <= now_unix),
            refresh_token_stored: oauth.refresh_token_stored,
        }),
        // Reported for a connector only: the broker binds a connector's
        // credentials, against its manifest list; the executor's broker
        // binds an executor credential by the same rule.
        intersected_hosts: manifest_hosts
            .map(|manifest| credential_release_hosts(shape, sealed_hosts, Some(manifest))),
    }
}

/// Every credential `manifest` declares with its role: the session's
/// `[[credentials]]` and then the executor's `[[executor_credentials]]`, each
/// in manifest order (`specs/REST-Service/API.md` §"Extensions", `role`).
fn declared_credentials(
    manifest: &ExtensionManifest,
) -> impl Iterator<Item = (&ah_extensions::schema::Credential, DeclaredCredentialRole)> {
    let session = manifest.credentials.iter().map(|c| (c, DeclaredCredentialRole::Session));
    let executor = manifest
        .executor_credentials
        .iter()
        .map(|c| (c, DeclaredCredentialRole::Executor));
    session.chain(executor)
}

/// Whether answering for `manifest` needs the vault: it declares a
/// credential of either role.
fn needs_vault_read(manifest: &ExtensionManifest) -> bool {
    declared_credentials(manifest).next().is_some()
}

/// The credential status of `manifest` (named `name`) given what the vault
/// read produced. `facts` is `None` when the vault was not read because the
/// manifest declares no credential of either role. `now_unix` decides
/// `expired`.
pub fn credential_status(
    name: &str,
    manifest: &ExtensionManifest,
    facts: Option<&VaultFacts>,
    now_unix: u64,
) -> ExtensionCredentialStatusResponse {
    let manifest_hosts = manifest
        .connector_policy
        .as_ref()
        .map(|policy| policy.allowed_egress_hosts.as_slice());
    let nothing_sealed: &[SealedServiceCredential] = &[];
    let (vault, vault_problem, sealed) = match facts {
        None => (CredentialVaultState::Readable, None, nothing_sealed),
        Some(VaultFacts::Read(entries)) => {
            (CredentialVaultState::Readable, None, entries.as_slice())
        }
        Some(VaultFacts::Absent) => (CredentialVaultState::Absent, None, nothing_sealed),
        Some(VaultFacts::Locked(reason)) => (
            CredentialVaultState::Locked,
            Some(reason.clone()),
            nothing_sealed,
        ),
        Some(VaultFacts::Unreadable(reason)) => (
            CredentialVaultState::Unreadable,
            Some(reason.clone()),
            nothing_sealed,
        ),
    };
    let readable = matches!(
        vault,
        CredentialVaultState::Readable | CredentialVaultState::Absent
    );
    let credentials = declared_credentials(manifest)
        .map(|(declared, role)| {
            let unmatched = |state| DeclaredCredentialStatus {
                name: declared.name.clone(),
                role,
                kind: declared.kind.as_str().to_string(),
                state,
                service: None,
                oauth: None,
                intersected_hosts: None,
            };
            if !readable {
                return unmatched(DeclaredCredentialState::Unknown);
            }
            // A declared service names one vault entry, `(name, service)`;
            // without one, every entry of that name is a candidate.
            let matches: Vec<&SealedServiceCredential> = sealed
                .iter()
                .filter(|entry| {
                    entry.name == declared.name
                        && declared.service.as_ref().is_none_or(|service| &entry.service == service)
                })
                .collect();
            match matches.as_slice() {
                [] => unmatched(DeclaredCredentialState::Missing),
                [entry] => sealed_status(declared, role, entry, manifest_hosts, now_unix),
                _ => unmatched(DeclaredCredentialState::Ambiguous),
            }
        })
        .collect();
    ExtensionCredentialStatusResponse {
        name: name.to_string(),
        vault,
        vault_problem,
        credentials,
    }
}

/// The state of each credential an Extension declares in the daemon's vault;
/// see the module documentation. Never returns a secret or token.
#[utoipa::path(
    get,
    path = "/api/v1/extensions/{name}/credential-status",
    params(("name" = String, Path, description = "The Extension name (`--with <name>`)")),
    responses(
        (status = 200, description = "Each declared credential's role (session or executor) and state: sealed, missing, ambiguous or unknown, the OAuth expiry and the intersected egress hosts; never a secret or token", body = ExtensionCredentialStatusResponse),
        (status = 400, description = "Not an Extension name"),
        (status = 404, description = "No such Extension, a multi-tenant server, or a server with no device vault"),
        (status = 422, description = "An installed Extension whose manifest cannot be read")
    ),
    tag = "extras"
)]
pub async fn extension_credential_status(
    State(state): State<AppState>,
    Path(name): Path<String>,
) -> ServerResult<Json<ExtensionCredentialStatusResponse>> {
    if state.config.deployment_mode == DeploymentMode::MultiTenant {
        return Err(ServerError::NotFound(
            "credential status is not available on a multi-tenant server: the vault it reads \
             is the daemon operator's own"
                .to_string(),
        ));
    }
    if !is_extension_name(&name) {
        return Err(ServerError::BadRequest(
            "not an Extension name: ASCII letters, digits, '.', '_' and '-', at most 128 bytes, \
             not starting with '.'"
                .to_string(),
        ));
    }
    // Filled from the daemon's credential registry at startup when not
    // configured (`dependencies.rs`); `None`: the server keeps no device vault.
    let reader = state.config.service_credential_facts.clone().ok_or_else(|| {
        ServerError::NotFound(
            "this server keeps no device vault, so it reports no credential status".to_string(),
        )
    })?;
    // Resolving built-ins reads the ah-lib chain, and the vault read unlocks
    // the vault: both blocking.
    let answer = tokio::task::spawn_blocking(move || {
        let store = InstalledWithBuiltins::with_default_ah_lib(
            ah_extensions::store::extensions_store_roots(),
        );
        let manifest = match store.layered().resolve(&name) {
            Ok(Some((manifest, _))) => manifest,
            Ok(None) => {
                return Err(ServerError::NotFound(format!(
                    "no Extension is named {name}"
                )));
            }
            Err(error) => {
                return Err(ServerError::UnprocessableEntity(format!("{error:#}")));
            }
        };
        let facts = needs_vault_read(&manifest).then(|| reader.read());
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or_default();
        Ok(credential_status(&name, &manifest, facts.as_deref(), now))
    })
    .await
    .map_err(|error| {
        ServerError::Internal(format!("reading the credential status failed: {error}"))
    })??;
    Ok(Json(answer))
}

#[cfg(test)]
mod tests {
    //! The projection over the real built-in manifests and hand-written vault
    //! facts (the vault read itself is tested against a real vault in
    //! `service_credential_status` and over the server in
    //! `tests/connector_credentials.rs`).

    use super::*;
    use crate::service_credential_status::SealedOAuthFacts;
    use ah_extensions::builtin::BuiltinCatalog;

    fn builtin(name: &str) -> ExtensionManifest {
        BuiltinCatalog::discover(&ah_lib_loader::AhLib::embedded())
            .get(name)
            .unwrap_or_else(|| panic!("built-in {name}"))
            .manifest
            .clone()
    }

    fn entry(name: &str, service: &str) -> SealedServiceCredential {
        SealedServiceCredential {
            name: name.into(),
            service: service.into(),
            oauth: None,
            allowed_egress_hosts: vec![],
        }
    }

    /// Sealed, missing and ambiguous by name and declared service; the OAuth
    /// expiry against the clock; the intersected hosts by the broker's rule.
    #[test]
    fn declared_credentials_are_matched_by_name_and_service_and_reported_without_secrets() {
        let docs = builtin("google-workspace-docs");
        let mut oauth = entry("google-workspace-oauth", "google-workspace");
        oauth.oauth = Some(SealedOAuthFacts {
            expires_at: Some(1_000),
            refresh_token_stored: false,
            allowed_egress_hosts: vec!["docs.googleapis.com".into(), "evil.example.com".into()],
        });
        let facts = VaultFacts::Read(vec![oauth.clone(), entry("unrelated", "x")]);

        let before = credential_status("google-workspace-docs", &docs, Some(&facts), 999);
        assert_eq!(before.vault, CredentialVaultState::Readable);
        let status = &before.credentials[0];
        assert_eq!(status.state, DeclaredCredentialState::Sealed);
        assert_eq!(status.kind, "oauth_subscription");
        assert_eq!(status.service.as_deref(), Some("google-workspace"));
        assert_eq!(
            status.oauth,
            Some(CredentialOAuthStatus {
                expires_at: Some(1_000),
                expired: false,
                refresh_token_stored: false
            })
        );
        assert_eq!(
            status.intersected_hosts.as_deref(),
            Some(&["docs.googleapis.com".to_string()][..]),
            "a sealed host the manifest does not name is not released to"
        );
        let at = credential_status("google-workspace-docs", &docs, Some(&facts), 1_000);
        assert!(
            at.credentials[0].oauth.as_ref().expect("oauth").expired,
            "expired at expiry"
        );

        let missing = credential_status(
            "google-workspace-docs",
            &docs,
            Some(&VaultFacts::Read(vec![])),
            0,
        );
        assert_eq!(
            missing.credentials[0].state,
            DeclaredCredentialState::Missing
        );
        assert_eq!(missing.credentials[0].service, None);

        // Decision H: the connector declares `service = "google-workspace"`, so
        // a same-named entry under another service is a different credential:
        // beside the declared one it changes nothing, and alone it is missing.
        let twice = VaultFacts::Read(vec![
            oauth.clone(),
            entry("google-workspace-oauth", "other"),
        ]);
        let beside = credential_status("google-workspace-docs", &docs, Some(&twice), 0);
        assert_eq!(beside.credentials[0].state, DeclaredCredentialState::Sealed);
        assert_eq!(
            beside.credentials[0].service.as_deref(),
            Some("google-workspace")
        );
        let elsewhere = VaultFacts::Read(vec![entry("google-workspace-oauth", "other")]);
        let only_other = credential_status("google-workspace-docs", &docs, Some(&elsewhere), 0);
        assert_eq!(
            only_other.credentials[0].state,
            DeclaredCredentialState::Missing,
            "an entry under another service is not the declared credential"
        );
        assert_eq!(only_other.credentials[0].service, None);

        // A credential that declares no service (only outside connectors) is
        // matched by name alone: two entries of its name are ambiguous.
        let mut undeclared = docs.clone();
        undeclared.credentials[0].service = None;
        let ambiguous = credential_status("google-workspace-docs", &undeclared, Some(&twice), 0);
        assert_eq!(
            ambiguous.credentials[0].state,
            DeclaredCredentialState::Ambiguous
        );
        assert!(ambiguous.credentials[0].oauth.is_none());
    }

    /// A static credential sealed with no host list takes the manifest's; a
    /// locked or unreadable vault leaves every credential unknown, with the
    /// reason; an absent one leaves them missing; no credentials, no read.
    #[test]
    fn vault_states_and_static_hosts_follow_the_spec() {
        let stripe = builtin("stripe-finance");
        let declared = stripe.credentials[0].name.clone();
        let facts = VaultFacts::Read(vec![entry(&declared, "stripe")]);
        let status = credential_status("stripe-finance", &stripe, Some(&facts), 0);
        assert_eq!(
            status.credentials[0].intersected_hosts.as_ref(),
            Some(&stripe.connector_policy.as_ref().expect("policy").allowed_egress_hosts)
        );
        assert!(status.credentials[0].oauth.is_none());

        for (facts, vault) in [
            (
                VaultFacts::Locked("no key".into()),
                CredentialVaultState::Locked,
            ),
            (
                VaultFacts::Unreadable("svc_x".into()),
                CredentialVaultState::Unreadable,
            ),
        ] {
            let status = credential_status("stripe-finance", &stripe, Some(&facts), 0);
            assert_eq!(status.vault, vault);
            assert!(status.vault_problem.is_some());
            assert!(status.credentials.iter().all(|c| c.state == DeclaredCredentialState::Unknown));
        }
        let absent = credential_status("stripe-finance", &stripe, Some(&VaultFacts::Absent), 0);
        assert_eq!(absent.vault, CredentialVaultState::Absent);
        assert!(absent.credentials.iter().all(|c| c.state == DeclaredCredentialState::Missing));

        let preset = builtin("legal-suite");
        let none = credential_status("legal-suite", &preset, None, 0);
        assert!(none.credentials.is_empty());
        assert_eq!(none.vault, CredentialVaultState::Readable);
    }

    /// The executor credentials follow the session ones, each with its role,
    /// matched and stated by the same rules (the operator's ruling of
    /// 2026-11-23 on M4's QuickBooks credential-card question); an
    /// executor-only connector reads the vault and lists its credential.
    #[test]
    fn executor_credentials_are_reported_after_the_session_ones_with_their_role() {
        let stripe = builtin("stripe-finance");
        let both = VaultFacts::Read(vec![
            entry("stripe-restricted-key", "stripe"),
            entry("stripe-write-key", "stripe"),
        ]);
        let status = credential_status("stripe-finance", &stripe, Some(&both), 0);
        let listed: Vec<_> =
            status.credentials.iter().map(|c| (c.name.as_str(), c.role, c.state)).collect();
        assert_eq!(
            listed,
            vec![
                (
                    "stripe-restricted-key",
                    DeclaredCredentialRole::Session,
                    DeclaredCredentialState::Sealed
                ),
                (
                    "stripe-write-key",
                    DeclaredCredentialRole::Executor,
                    DeclaredCredentialState::Sealed
                ),
            ]
        );
        assert_eq!(
            status.credentials[1].intersected_hosts.as_ref(),
            Some(&stripe.connector_policy.as_ref().expect("policy").allowed_egress_hosts),
            "the executor's broker binds by the same release rule"
        );
        let session_only = VaultFacts::Read(vec![entry("stripe-restricted-key", "stripe")]);
        let status = credential_status("stripe-finance", &stripe, Some(&session_only), 0);
        assert_eq!(
            status.credentials[1].state,
            DeclaredCredentialState::Missing
        );

        let quickbooks = builtin("quickbooks-accounting");
        assert!(
            quickbooks.credentials.is_empty(),
            "option 4: no session credential"
        );
        let status = credential_status(
            "quickbooks-accounting",
            &quickbooks,
            Some(&VaultFacts::Read(vec![])),
            0,
        );
        assert_eq!(status.credentials.len(), 1);
        assert_eq!(status.credentials[0].name, "qbo-write-oauth");
        assert_eq!(status.credentials[0].role, DeclaredCredentialRole::Executor);
        assert_eq!(
            status.credentials[0].state,
            DeclaredCredentialState::Missing
        );
        assert!(
            needs_vault_read(&quickbooks),
            "an executor-only connector reads the vault"
        );
        assert!(!needs_vault_read(&builtin("legal-suite")));
    }

    #[test]
    fn extension_names_cannot_leave_the_store() {
        for good in ["stripe-finance", "a", "x_y.z"] {
            assert!(is_extension_name(good), "{good}");
        }
        for bad in [
            "", ".", "..", "../etc", "a/b", "a\\b", ".hidden", "a b", "é",
        ] {
            assert!(!is_extension_name(bad), "{bad}");
        }
        assert!(!is_extension_name(&"a".repeat(MAX_EXTENSION_NAME_LEN + 1)));
    }
}
