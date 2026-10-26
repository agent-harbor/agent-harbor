// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Service-scoped credential CLI path (Extras milestone EX1).
//!
//! `ah credentials add/import/list/remove` accept **named service secrets** —
//! credentials beyond the agent logins (the Figma PAT/OAuth is the first,
//! Extras §"Credential Integration") — keyed by `(name, service)`. Each secret
//! is sealed as a personal vault object with its own per-secret DEK under the
//! existing RUK → UMK → identity → DEK envelope (**no new crypto**), so it
//! syncs, shares (single-DEK re-wrap), and rotates like any credential.
//!
//! The agent-login path in [`super::commands`] is unchanged; these helpers are
//! only reached when the caller passes `--service`.
#![allow(clippy::disallowed_methods)] // CLI is allowed to print to stdout/stderr

use ah_credentials::CredentialsConfig;
use ah_vault::{ServiceCredentialKind, Vault};
use anyhow::{Result, anyhow, bail};
use clap::ValueEnum;
use serde_json::json;

/// The registered service-credential kinds, as a CLI `--kind` value. Mirrors
/// [`ah_vault::ServiceCredentialKind`] / the `AuthMode` classes; the spellings
/// are exactly `bearer_token` / `oauth_subscription` / `api_key`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServiceKindArg {
    /// Opaque provider-native bearer token (`bearer_token`); a Figma PAT.
    BearerToken,
    /// OAuth / subscription token credential (`oauth_subscription`).
    OauthSubscription,
    /// Standard API-key credential (`api_key`).
    ApiKey,
}

impl From<ServiceKindArg> for ServiceCredentialKind {
    fn from(k: ServiceKindArg) -> Self {
        match k {
            ServiceKindArg::BearerToken => ServiceCredentialKind::BearerToken,
            ServiceKindArg::OauthSubscription => ServiceCredentialKind::OauthSubscription,
            ServiceKindArg::ApiKey => ServiceCredentialKind::ApiKey,
        }
    }
}

/// A resolved service-credential to seal into the vault.
pub struct ServiceCredentialInput {
    /// The credential name (e.g. `figma-pat`).
    pub name: String,
    /// The service the credential is for (e.g. `figma`).
    pub service: String,
    /// The registered credential kind.
    pub kind: ServiceCredentialKind,
    /// The secret material (a text token).
    pub secret: String,
}

impl ServiceCredentialInput {
    /// Serialize to the self-describing JSON payload sealed into the vault. The
    /// round-trip is byte-preserving; the launch-time injector reads `secret`
    /// back out and never writes it to the repo.
    fn to_payload(&self) -> Result<Vec<u8>> {
        let value = json!({
            "name": self.name,
            "service": self.service,
            "kind": self.kind.as_str(),
            "secret": self.secret,
        });
        Ok(serde_json::to_vec(&value)?)
    }
}

/// Open the local vault and unlock it, erroring when no vault is enrolled. The
/// service-credential seal needs the live UMK to wrap the fresh per-secret DEK.
fn open_unlocked_vault(
    config: &CredentialsConfig,
    vault_passphrase: Option<String>,
) -> Result<Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "no vault on this device (run `ah login` first); service credentials require an enrolled vault"
        );
    }
    super::vault_unlock::unlock_vault(&mut vault, vault_passphrase)?;
    Ok(vault)
}

/// Open the local vault without unlocking (list/remove operate on opaque
/// ciphertext metadata, so no UMK is needed).
fn open_vault(config: &CredentialsConfig) -> Result<Vault> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "no vault on this device (run `ah login` first); service credentials require an enrolled vault"
        );
    }
    Ok(vault)
}

/// `ah credentials add --service … --credential … --kind …` (and the `import`
/// path, which resolves the secret from a file/env first): seal a named service
/// credential into the vault, rotating in place if one already exists.
pub fn add_service_credential(
    config: &CredentialsConfig,
    input: ServiceCredentialInput,
    vault_passphrase: Option<String>,
    json_output: bool,
    action: &str,
) -> Result<()> {
    let existed = {
        let vault = open_vault(config)?;
        vault
            .service_credential_ids()?
            .contains(&ah_vault::svc_object_id(&input.name, &input.service))
    };
    let payload = input.to_payload()?;
    let mut vault = open_unlocked_vault(config, vault_passphrase)?;
    let id = vault.seal_service_credential(&input.name, &input.service, &payload)?;

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "action": if existed { "rotated" } else { action },
                "name": input.name,
                "service": input.service,
                "kind": input.kind.as_str(),
                "object_id": id,
            }))?
        );
    } else {
        let verb = if existed { "Rotated" } else { "Sealed" };
        println!(
            "{verb} service credential '{}' for service '{}' ({}) into the vault [{}].",
            input.name,
            input.service,
            input.kind.as_str(),
            id
        );
    }
    Ok(())
}

/// `ah credentials list --services`: list the sealed service-credential object
/// ids present in the vault.
pub fn list_service_credentials(config: &CredentialsConfig, json_output: bool) -> Result<()> {
    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let vault = Vault::open(&credentials_dir);
    let ids = if vault.is_initialized() {
        vault.service_credential_ids()?
    } else {
        Vec::new()
    };

    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "service_credentials": ids }))?
        );
    } else if ids.is_empty() {
        println!("No service credentials in the vault.");
    } else {
        println!("Service credentials ({}):", ids.len());
        for id in &ids {
            println!("  {id}");
        }
    }
    Ok(())
}

/// `ah credentials remove --service … <name>`: delete a sealed service
/// credential from the vault.
pub fn remove_service_credential(
    config: &CredentialsConfig,
    name: &str,
    service: &str,
    json_output: bool,
) -> Result<()> {
    let mut vault = open_vault(config)?;
    let removed = vault.remove_service_credential(name, service)?;
    if !removed {
        bail!("no service credential '{name}' for service '{service}' in the vault");
    }
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "removed": name,
                "service": service,
            }))?
        );
    } else {
        println!("Removed service credential '{name}' for service '{service}'.");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn test_credentials_config(temp_dir: &tempfile::TempDir) -> CredentialsConfig {
        CredentialsConfig {
            storage_path: Some(temp_dir.path().to_path_buf()),
            default_accounts: HashMap::new(),
            auto_verify: Default::default(),
            usage_refresh: Default::default(),
            crypto: Default::default(),
            selection_strategy: Default::default(),
            proxy_auto_switch: false,
            codex: Default::default(),
            entitlement: Default::default(),
            base_config_dir: None,
            ah_home_override: None,
        }
    }

    /// The CLI service-credential path seals a figma-pat into the vault, lists +
    /// retrieves it byte-identically, rotates it, and removes it — exercising the
    /// add/list/remove plumbing against a real vault.
    #[test]
    #[serial_test::parallel(env)]
    fn service_credential_cli_add_list_open_rotate_remove() {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let config = test_credentials_config(&temp_dir);
        let dir = config.storage_dir().expect("storage dir");

        // Enroll a vault so the service-credential path has somewhere to seal.
        {
            let mut v = Vault::open(&dir);
            v.create("svc-cli-passphrase").expect("create vault");
        }

        let input = ServiceCredentialInput {
            name: "figma-pat".to_string(),
            service: "figma".to_string(),
            kind: ServiceKindArg::BearerToken.into(),
            secret: "figd_CLI-figma-pat-secret-123".to_string(),
        };
        add_service_credential(
            &config,
            input,
            Some("svc-cli-passphrase".to_string()),
            true,
            "added",
        )
        .expect("add service credential");

        // The vault now lists the service credential id.
        let ids = {
            let v = Vault::open(&dir);
            v.service_credential_ids().expect("list ids")
        };
        assert_eq!(ids, vec![ah_vault::svc_object_id("figma-pat", "figma")]);

        // Retrieval yields the sealed JSON with the secret intact.
        {
            let mut v = Vault::open(&dir);
            v.unlock("svc-cli-passphrase").expect("unlock");
            let bytes = v.open_service_credential("figma-pat", "figma").expect("open");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(value["kind"], "bearer_token");
            assert_eq!(value["secret"], "figd_CLI-figma-pat-secret-123");
        }

        // Rotate: re-add with a fresh secret; retrieval reflects the new value.
        let rotated = ServiceCredentialInput {
            name: "figma-pat".to_string(),
            service: "figma".to_string(),
            kind: ServiceKindArg::BearerToken.into(),
            secret: "figd_CLI-figma-pat-ROTATED-456".to_string(),
        };
        add_service_credential(
            &config,
            rotated,
            Some("svc-cli-passphrase".to_string()),
            true,
            "added",
        )
        .expect("rotate service credential");
        {
            let mut v = Vault::open(&dir);
            v.unlock("svc-cli-passphrase").expect("unlock");
            let bytes = v.open_service_credential("figma-pat", "figma").expect("open");
            let value: serde_json::Value = serde_json::from_slice(&bytes).expect("json");
            assert_eq!(value["secret"], "figd_CLI-figma-pat-ROTATED-456");
        }

        // Remove: the object is gone, and a second remove reports nothing to do.
        remove_service_credential(&config, "figma-pat", "figma", true).expect("remove");
        let ids_after = {
            let v = Vault::open(&dir);
            v.service_credential_ids().expect("list ids")
        };
        assert!(
            ids_after.is_empty(),
            "service credential removed from the vault"
        );
        assert!(
            remove_service_credential(&config, "figma-pat", "figma", true).is_err(),
            "removing a missing service credential errors"
        );
    }
}
