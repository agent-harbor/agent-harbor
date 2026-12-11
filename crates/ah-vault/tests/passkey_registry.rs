// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The vault's passkey registry: "two passkeys, not one with two uses". Each
//! role holds its own credentials under its own RP ID; re-enrolling a
//! credential for its role replaces it, and one credential id is never
//! registered for both roles, nor a role under the other role's RP ID.

use std::path::PathBuf;

use ah_vault::{CredentialRegistry, CredentialRole, RegisteredCredential, RpId, VaultError};

fn log_file(test: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("ah-vault-passkey-registry-tests");
    std::fs::create_dir_all(&dir).expect("log dir");
    dir.join(format!("{test}-{}.log", std::process::id()))
}

fn credential(role: CredentialRole, id: &str) -> RegisteredCredential {
    RegisteredCredential {
        role,
        rp_id: role.rp_id(),
        credential_id: id.to_string(),
    }
}

#[test]
fn each_role_keeps_its_own_credentials() {
    let log = log_file("each_role_keeps_its_own_credentials");
    let mut registry = CredentialRegistry::new();
    assert!(registry.is_empty());
    registry
        .register(credential(CredentialRole::VaultUnlock, "cred-vault"))
        .expect("vault");
    registry
        .register(credential(CredentialRole::Authorization, "cred-auth"))
        .expect("a separate credential for the other role");
    assert_eq!(registry.len(), 2);
    assert_eq!(
        registry.role_of("cred-vault"),
        Some(CredentialRole::VaultUnlock)
    );
    assert_eq!(
        registry.role_of("cred-auth"),
        Some(CredentialRole::Authorization)
    );
    assert_eq!(registry.role_of("cred-unknown"), None);

    // Re-enrolling on the same authenticator replaces the credential.
    registry
        .register(credential(CredentialRole::VaultUnlock, "cred-vault"))
        .expect("re-enrollment");
    assert_eq!(registry.len(), 2);
    // Another authenticator adds a second credential for the same role.
    registry
        .register(credential(CredentialRole::VaultUnlock, "cred-vault-2"))
        .expect("a second authenticator");
    let vault_ids: Vec<_> = registry
        .for_role(CredentialRole::VaultUnlock)
        .iter()
        .map(|c| c.credential_id.as_str())
        .collect();
    assert_eq!(vault_ids, ["cred-vault", "cred-vault-2"]);
    assert_eq!(registry.for_role(CredentialRole::Authorization).len(), 1);
    std::fs::write(&log, format!("{registry:?}\n")).expect("log");
}

#[test]
fn one_credential_for_both_roles_or_under_the_wrong_rp_id_is_refused() {
    let log = log_file("one_credential_for_both_roles_is_refused");
    let mut registry = CredentialRegistry::new();
    registry
        .register(credential(CredentialRole::VaultUnlock, "cred-shared"))
        .expect("vault");

    match registry.register(credential(CredentialRole::Authorization, "cred-shared")) {
        Err(VaultError::RpIdSeparation(message)) => {
            assert!(message.contains("cred-shared"), "{message}");
            assert!(message.contains("vault-unlock"), "{message}");
        }
        other => panic!("expected an RP-ID separation refusal, got {other:?}"),
    }
    let misplaced = RegisteredCredential {
        role: CredentialRole::VaultUnlock,
        rp_id: RpId::authorization(),
        credential_id: "cred-misplaced".to_string(),
    };
    assert!(matches!(
        registry.register(misplaced),
        Err(VaultError::RpIdSeparation(_))
    ));
    assert_eq!(registry.len(), 1, "a refusal registers nothing");
    assert_eq!(
        registry.role_of("cred-shared"),
        Some(CredentialRole::VaultUnlock)
    );
    assert_eq!(registry.role_of("cred-misplaced"), None);
    std::fs::write(&log, "refused both\n").expect("log");
}
