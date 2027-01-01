// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What counts as a credential for each listener of the standalone server,
//! for the rule of [`super::bind_policy`] and the ACP gateway's own
//! (`acp::gateway`): a listener counts as authenticated only when its own
//! authentication makes every request present one.

use crate::auth::AuthConfig;
use crate::config::{AcpAuthPolicy, DeploymentMode, ServerConfig};

/// Whether the REST API of a server with `config` makes every request
/// authenticate.
///
/// In single-user mode a request without a credential is served as the
/// tenant-zero owner unless an API key, named keys, a bootstrap state or a JWT
/// secret is configured (`middleware::tenant`). A multi-tenant server never
/// does that: each request resolves to an organization through its own
/// credential or is refused, so it authenticates whatever `[auth]` holds.
///
/// A server with the platform's identity fixtures
/// (`local_identity_fixtures_enabled`) lets any caller sign up, so it never
/// counts, whatever else it is configured with. Neither does one with a blank
/// credential.
pub fn rest_requests_must_authenticate(config: &ServerConfig) -> bool {
    if config.platform.enabled && config.platform.local_identity_fixtures_enabled {
        return false;
    }
    let auth = AuthConfig::from_server_config(config);
    if has_a_blank_credential(&auth) {
        return false;
    }
    config.deployment_mode != DeploymentMode::SingleUser || auth.requires_auth()
}

/// Whether a credential of `auth` is empty or white space only. An empty key
/// lets a caller in who knows none, and anyone can sign a token with an empty
/// JWT secret, so one blank credential makes the whole configuration no login.
fn has_a_blank_credential(auth: &AuthConfig) -> bool {
    let blank = |secret: &String| secret.trim().is_empty();
    auth.api_key.as_ref().is_some_and(blank)
        || auth.jwt_secret.as_ref().is_some_and(blank)
        || auth.api_keys.as_ref().is_some_and(|keys| keys.keys().any(blank))
}

/// Whether an ACP listener with `policy` and the server's `auth` makes every
/// connection authenticate.
///
/// The ACP transport admits a connection without a credential when its policy
/// is [`AcpAuthPolicy::Anonymous`] or when `auth` requires none
/// (`acp::transport`). It does not go through the REST tenant middleware, so a
/// multi-tenant deployment does not count here as it does for REST: only a
/// configured credential and a policy other than anonymous do.
pub fn acp_requests_must_authenticate(policy: AcpAuthPolicy, auth: &AuthConfig) -> bool {
    policy != AcpAuthPolicy::Anonymous && auth.requires_auth() && !has_a_blank_credential(auth)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth_with_key() -> AuthConfig {
        AuthConfig::from_server_config(&ServerConfig {
            api_key: Some("made-up-test-key".to_string()),
            ..ServerConfig::default()
        })
    }

    /// An ACP listener counts as authenticated only with a configured
    /// credential and a policy other than anonymous: anonymous with a key, and
    /// the inherited policy without one, are no credential.
    #[test]
    fn an_acp_listener_counts_as_authenticated_only_with_a_credential_it_requires() {
        let without_key = AuthConfig::from_server_config(&ServerConfig::default());
        assert!(
            !without_key.requires_auth(),
            "vacuity: the default server has no credential"
        );
        assert!(acp_requests_must_authenticate(
            AcpAuthPolicy::InheritRestAuth,
            &auth_with_key()
        ));
        assert!(!acp_requests_must_authenticate(
            AcpAuthPolicy::Anonymous,
            &auth_with_key()
        ));
        assert!(!acp_requests_must_authenticate(
            AcpAuthPolicy::InheritRestAuth,
            &without_key
        ));
        assert!(!acp_requests_must_authenticate(
            AcpAuthPolicy::Anonymous,
            &without_key
        ));
    }

    /// A multi-tenant deployment is authenticated for REST, but not for ACP
    /// without a credential, because ACP does not resolve tenants through the
    /// REST middleware.
    #[test]
    fn a_multi_tenant_server_without_a_credential_is_authenticated_for_rest_only() {
        let config = ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            ..ServerConfig::default()
        };
        let auth = AuthConfig::from_server_config(&config);
        assert!(
            !auth.requires_auth(),
            "vacuity: no credential is configured"
        );
        assert!(rest_requests_must_authenticate(&config));
        assert!(!acp_requests_must_authenticate(
            AcpAuthPolicy::InheritRestAuth,
            &auth
        ));
    }

    /// Anyone can sign up on a server with the identity fixtures, so it does
    /// not count as authenticated, with a key too. Control: the same server
    /// without the fixtures does.
    #[test]
    fn a_server_with_identity_fixtures_never_counts_as_authenticated() {
        let mut config = ServerConfig {
            deployment_mode: DeploymentMode::MultiTenant,
            api_key: Some("made-up-test-key".to_string()),
            ..ServerConfig::default()
        };
        config.platform.enabled = true;
        assert!(
            rest_requests_must_authenticate(&config),
            "the control was refused"
        );
        config.platform.local_identity_fixtures_enabled = true;
        assert!(
            !rest_requests_must_authenticate(&config),
            "a server anyone can sign up on counted as authenticated"
        );
    }

    /// A blank API key, JWT secret or `api_keys` entry is no login, for REST
    /// and for ACP. Control: the same fields with a value are one.
    #[test]
    fn an_empty_login_counts_as_none() {
        let with = |field: &str, secret: &str| {
            let mut config = ServerConfig::default();
            match field {
                "api_key" => config.api_key = Some(secret.to_string()),
                "jwt_secret" => config.jwt_secret = Some(secret.to_string()),
                _ => {
                    config.api_keys = Some([(secret.to_string(), "tester".to_string())].into());
                }
            }
            config
        };
        for field in ["api_key", "jwt_secret", "api_keys"] {
            for (secret, counts) in [("made-up-test-value", true), ("", false), (" ", false)] {
                let config = with(field, secret);
                let auth = AuthConfig::from_server_config(&config);
                assert_eq!(
                    rest_requests_must_authenticate(&config),
                    counts,
                    "REST counted {field} {secret:?} wrongly"
                );
                assert_eq!(
                    acp_requests_must_authenticate(AcpAuthPolicy::InheritRestAuth, &auth),
                    counts,
                    "ACP counted {field} {secret:?} wrongly"
                );
                let multi_tenant = ServerConfig {
                    deployment_mode: DeploymentMode::MultiTenant,
                    ..config
                };
                assert_eq!(
                    rest_requests_must_authenticate(&multi_tenant),
                    counts,
                    "multi-tenant REST counted {field} {secret:?} wrongly"
                );
            }
        }
    }
}
