// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Launcher projection of a credential to a remote executor (Self-Hosted-Fleet
//! M7; `specs/Self-Hosted-Fleet.md` § 3.6 "Launcher projection").
//!
//! `ah agent start --server <S> --executor <ID> --account <A>` places a session
//! on another machine. That machine needs the account's credential, and the
//! server that places the session must not hold it. This module is both ends:
//!
//! - **Launching device** ([`project_account`]): resolves the account from its
//!   own registry / unlocked vault, builds the
//!   [`ProjectionPayload`](ah_credentials::projection::ProjectionPayload) (a
//!   Claude setup token; any other account is refused with the reason) and seals
//!   it for the executor's vault device. The result is a
//!   [`SealedCredentialProjection`], ciphertext and routing only, which the
//!   task creation request carries as the `agentHarbor.credentialProjection`
//!   label.
//! - **Executor** ([`VaultProjectionOpener`]): when the placed `ExecuteAgent`
//!   arrives, opens the envelope with this host's vault device key and returns
//!   the launch environment (`CLAUDE_CODE_OAUTH_TOKEN`, `ANTHROPIC_API_KEY`
//!   blanked) that is merged into the agent's environment. The credential
//!   exists in plaintext only in the launching device and, for the agent's
//!   lifetime, in the agent process environment on the executor.
//!
//! The executor tells launching devices which vault device it is by advertising
//! the [`VAULT_DEVICE_FEATURE`] feature ([`vault_device_feature`]); the
//! launching device reads it with [`executor_vault_device`]. A host that is not
//! a vault device advertises nothing, and a launch addressed to it fails before
//! any task is created.
//!
//! Nothing here logs or returns a credential in an error.

use ah_credentials::CredentialsConfig;
use ah_credentials::projection::ProjectionPayload;
use ah_domain_types::executor_features::{
    FeatureDescriptor, FeatureHealth, FeatureName, FeatureScope,
};
use ah_executor_control_proto::SealedCredentialProjection;
use ah_vault::Vault;
use anyhow::{Context, Result, anyhow, bail};

use crate::credentials::vault_bridge;
use crate::credentials::vault_unlock::{self, PromptPolicy, UnlockedHow};

/// The feature an executor that is a vault device advertises. Its
/// `deviceId` attribute is the executor host's vault device id.
pub const VAULT_DEVICE_FEATURE: &str = "vault.device";
/// The attribute of [`VAULT_DEVICE_FEATURE`] that names the device.
pub const VAULT_DEVICE_ID_ATTRIBUTE: &str = "deviceId";

/// The [`VAULT_DEVICE_FEATURE`] descriptor for this host, or `None` when it is
/// not a vault device (no vault, or no device record): only the id is read,
/// never a key.
pub fn vault_device_feature(config: &CredentialsConfig) -> Option<FeatureDescriptor> {
    let device_id = ah_credentials::held::this_host_device_id(config)?;
    Some(FeatureDescriptor {
        name: FeatureName::new(VAULT_DEVICE_FEATURE).ok()?,
        version: "1.0.0".to_string(),
        attributes: std::collections::BTreeMap::from([(
            VAULT_DEVICE_ID_ATTRIBUTE.to_string(),
            serde_json::Value::String(device_id),
        )]),
        scope: FeatureScope::SystemWide,
        health: FeatureHealth::Available,
    })
}

/// The vault device id an executor advertises in its `features` (the body of
/// `GET /api/v1/executors/{id}/features`), or an error naming what to do.
pub fn vault_device_from_features(
    executor_id: &str,
    features: &serde_json::Value,
) -> Result<String> {
    features
        .get("features")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .find(|feature| feature.get("name").and_then(serde_json::Value::as_str) == Some(VAULT_DEVICE_FEATURE))
        .and_then(|feature| {
            feature
                .get("attributes")
                .and_then(|a| a.get(VAULT_DEVICE_ID_ATTRIBUTE))
                .and_then(serde_json::Value::as_str)
        })
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            anyhow!(
                "executor {executor_id} does not advertise a vault device ({VAULT_DEVICE_FEATURE}), \
                 so a credential cannot be sealed for it. Enroll that machine as a device of your \
                 vault (`ah credentials device enroll` there) and restart its daemon, or pull the \
                 account on it"
            )
        })
}

/// Seal the credential of the account `account_ident` for the vault device
/// `device_id` (an executor host's), on the launching device.
///
/// The account is read from this device's registry (through the vault for an
/// encrypted-at-rest entry) and must be a Claude setup-token account
/// ([`ProjectionPayload::for_account`] refuses anything else with the reason).
/// The vault must be unlockable here: the envelope is sealed under the vault's
/// keys, so a locked vault with no passphrase source fails, naming the remedy.
pub async fn project_account(
    config: &CredentialsConfig,
    account_ident: &str,
    device_id: &str,
    passphrase: Option<String>,
) -> Result<SealedCredentialProjection> {
    let registry = ah_credentials::storage::load_registry(config)
        .await
        .context("load the credential registry")?;
    // An `<agent>:<name>` label (what `ah accounts list` prints) names only
    // that agent's account; a bare name or alias is the first account
    // carrying it.
    let label = crate::agent::account_resolution::LaunchAccount::parse(account_ident)
        .ok()
        .and_then(|label| label.agent.map(|agent| (agent, label.name)));
    let account = match &label {
        Some((agent, name)) => registry
            .accounts_for_agent(agent)
            .into_iter()
            .find(|account| account.name == *name || account.has_alias(name)),
        None => registry.find_account(account_ident),
    }
    .cloned()
    .ok_or_else(|| anyhow!("account '{account_ident}' not found"))?;
    let credential = vault_bridge::read_account_credentials_for_launch(config, &account)
        .await
        .with_context(|| format!("read the credential of account '{}'", account.name))?;
    let payload =
        ProjectionPayload::for_account(&account, credential).map_err(|e| anyhow!("{e}"))?;

    let credentials_dir = config
        .storage_dir()
        .map_err(|e| anyhow!("resolve credentials storage dir: {e}"))?;
    let mut vault = Vault::open(&credentials_dir);
    if !vault.is_initialized() {
        bail!(
            "this device has no vault to seal the credential with; run `ah credentials init` or \
             `ah credentials device enroll`"
        );
    }
    vault_unlock::try_unlock_vault(&mut vault, passphrase, PromptPolicy::IfTerminal)
        .context("unlock the vault to seal the credential")?
        .ok_or_else(|| {
            anyhow!(
                "the vault is locked; unlock it (`ah credentials unlock`, or set \
                 AH_VAULT_PASSPHRASE) to project a credential to an executor"
            )
        })?;

    // Per launch, random, non-secret: it binds the envelope to this launch.
    let context = uuid::Uuid::new_v4().simple().to_string();
    let envelope = vault
        .seal_projection(device_id, &context, &payload.to_bytes()?)
        .map_err(|e| anyhow!("seal the credential for device {device_id}: {e}"))?;
    vault.lock();
    Ok(SealedCredentialProjection {
        device_id: device_id.to_string(),
        context,
        envelope: hex_encode(&envelope),
    })
}

/// Why an executor could not open a projection. The message names the remedy;
/// it never carries credential material.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct ProjectionOpenError(pub String);

/// The executor side: opens a [`SealedCredentialProjection`] with this host's
/// vault device key.
#[derive(Debug, Clone)]
pub struct VaultProjectionOpener {
    config: CredentialsConfig,
}

impl VaultProjectionOpener {
    /// An opener over the vault `config` names.
    pub fn new(config: CredentialsConfig) -> Self {
        Self { config }
    }

    /// An opener over this process's default credentials directory
    /// (`$AH_HOME/credentials`): what the executor daemon uses.
    pub fn from_environment() -> Self {
        Self::new(CredentialsConfig::default())
    }

    /// Open `projection` for a launch of `agent` and return the environment to
    /// give the agent process. Blocking (a key derivation): call it from a
    /// blocking context.
    ///
    /// The device private key is sealed at rest under the passphrase-derived
    /// key, so the vault must be unlocked with the passphrase
    /// (`AH_VAULT_PASSPHRASE`, `AH_VAULT_PASSPHRASE_FILE` or the passphrase
    /// file): an OS-keystore unlock does not open it.
    pub fn open_blocking(
        &self,
        agent: &str,
        projection: &SealedCredentialProjection,
    ) -> Result<Vec<(String, String)>, ProjectionOpenError> {
        let fail = |message: &str| ProjectionOpenError(message.to_string());
        let credentials_dir = self
            .config
            .storage_dir()
            .map_err(|_| fail("the executor's credentials directory cannot be resolved"))?;
        let mut vault = Vault::open(&credentials_dir);
        if !vault.is_initialized() {
            return Err(fail(
                "this executor host is not a vault device; run `ah credentials device enroll` \
                 on it",
            ));
        }
        let this_device = vault
            .read_this_device()
            .map_err(|_| fail("this executor host has no vault device record"))?;
        if this_device.id != projection.device_id {
            return Err(fail(
                "the credential projection is addressed to another device",
            ));
        }
        match vault_unlock::try_unlock_vault(&mut vault, None, PromptPolicy::Never) {
            Ok(Some(UnlockedHow::Passphrase(_) | UnlockedHow::SystemdCredential(_))) => {}
            Ok(Some(UnlockedHow::OsKeychain)) => {
                return Err(fail(
                    "the executor's vault was unlocked through the OS keystore, which cannot \
                     open its device key; set AH_VAULT_PASSPHRASE in the executor daemon's \
                     environment",
                ));
            }
            Ok(None) | Err(_) => {
                return Err(fail(
                    "the executor's vault is locked; set AH_VAULT_PASSPHRASE in the executor \
                     daemon's environment",
                ));
            }
        }
        let envelope = hex_decode(&projection.envelope)
            .ok_or_else(|| fail("the credential projection is malformed"))?;
        let plaintext = vault
            .open_projection(&projection.context, &envelope)
            .map_err(|_| fail("the credential projection could not be opened on this device"))?;
        vault.lock();
        let payload =
            ProjectionPayload::parse(&plaintext).map_err(|e| ProjectionOpenError(e.to_string()))?;
        payload
            .launch_env(agent, chrono::Utc::now().timestamp_millis())
            .map_err(|e| ProjectionOpenError(e.to_string()))
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn hex_decode(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn hex_round_trips_and_rejects_garbage() {
        let bytes = [0u8, 1, 0xab, 0xff];
        assert_eq!(hex_decode(&hex_encode(&bytes)), Some(bytes.to_vec()));
        assert_eq!(hex_decode("abc"), None);
        assert_eq!(hex_decode("zz"), None);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn the_vault_device_is_read_from_the_advertised_features() {
        let features = serde_json::json!({ "features": [
            { "name": "os.linux", "version": "1.0.0" },
            { "name": VAULT_DEVICE_FEATURE, "attributes": { "deviceId": "abc123" } },
        ]});
        assert_eq!(
            vault_device_from_features("exec-1", &features).unwrap(),
            "abc123"
        );
        let without = serde_json::json!({ "features": [{ "name": "os.linux" }] });
        let error = vault_device_from_features("exec-1", &without).unwrap_err().to_string();
        assert!(
            error.contains("exec-1") && error.contains("device enroll"),
            "{error}"
        );
    }
}
