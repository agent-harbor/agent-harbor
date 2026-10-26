// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local capture proxy's persistent **device CA** (macOS).
//!
//! Normative text: `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key
//! custody ("The CAs", RLP-AREQ2 and RLP-AREQ3). Go-based agents verify TLS
//! only against the macOS trust settings, so a CA made per session can never
//! be trusted by them; one persistent CA can, once, at installation. It is
//! name-constrained to the intercepted provider hosts
//! ([`crate::remote::ca::name_constraints_for`] with no public names), its
//! certificate lives in `<llm-proxy state dir>/device-ca/` (`ca.pem`,
//! `ca.json`) and its key in the Keychain, never in a file.
//!
//! Only `ah health fix-proxy-trust` (and the installer through it) creates or
//! replaces the device CA. A launch only reads it ([`load_for_launch`]) and
//! falls back to a per-session CA, with a warning naming the repair command,
//! when it is missing, its key is not readable without a dialog, or it does
//! not cover a routed host. On other platforms the local proxy keeps its
//! per-session CA, whose key never leaves the proxy process.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use ah_proxy_ca_custody::{
    CaKeyStore, CustodyPlatform, FIX_PROXY_TRUST_COMMAND, KeystoreInteraction, key_users,
};

use crate::remote::state::dns_name_permitted;
use crate::remote::{CaStateDir, ProxyCa};

/// The device CA's directory under the LLM proxy state directory.
pub const DEVICE_CA_DIR_NAME: &str = "device-ca";

/// The device CA's common name.
pub const DEVICE_CA_COMMON_NAME: &str = "Agent Harbor Local LLM Proxy CA";

/// Whether `platform` uses a persistent device CA for the local proxy.
pub const fn platform_uses_device_ca(platform: CustodyPlatform) -> bool {
    matches!(platform, CustodyPlatform::MacOs)
}

/// `<llm_proxy_state_dir>/device-ca`.
pub fn device_ca_dir(llm_proxy_state_dir: &Path) -> PathBuf {
    llm_proxy_state_dir.join(DEVICE_CA_DIR_NAME)
}

/// The device CA directory, keeping its key in `store` and never in a file
/// (the device CA exists only where the OS store is the policy's only place).
pub fn device_ca_state(dir: impl Into<PathBuf>, store: Arc<dyn CaKeyStore>) -> CaStateDir {
    CaStateDir::new(dir)
        .with_common_name(DEVICE_CA_COMMON_NAME)
        .with_key_store(store, false)
}

/// The OS secret store an Agent Harbor binary uses for proxy CA keys: on
/// macOS the login Keychain with an access list of this binary and its
/// `sibling_name` (`ah` for `llm-api-proxy`, and the reverse) plus `extra`.
pub fn os_key_store(
    interaction: KeystoreInteraction,
    sibling_name: &str,
    extra: &[PathBuf],
) -> Arc<dyn CaKeyStore> {
    let users = std::env::current_exe()
        .map(|exe| key_users(&exe, sibling_name, extra))
        .unwrap_or_default();
    ah_proxy_ca_custody::os_store(interaction, users)
}

/// The device CA for a launch whose listener serves `hosts`: `Some` when it
/// loads without a dialog and permits every host, `None` (with a warning
/// naming the repair command) otherwise.
pub fn load_for_launch(dir: &Path, hosts: &[String]) -> Option<ProxyCa> {
    load_for_launch_with(
        dir,
        os_key_store(KeystoreInteraction::NotAllowed, "ah", &[]),
        hosts,
    )
}

/// [`load_for_launch`] with an explicit key store.
pub fn load_for_launch_with(
    dir: &Path,
    store: Arc<dyn CaKeyStore>,
    hosts: &[String],
) -> Option<ProxyCa> {
    let ca = match device_ca_state(dir, store).load(&[]) {
        Ok(ca) => ca,
        Err(error) => {
            tracing::warn!(
                dir = %dir.display(),
                error = %error,
                "the device CA cannot be used, so this launch signs with a per-session CA; agents \
                 that verify only against the system trust settings will refuse it. Run \
                 `{FIX_PROXY_TRUST_COMMAND}`"
            );
            return None;
        }
    };
    let constraints = &ca.metadata().name_constraints;
    let uncovered: Vec<&str> = hosts
        .iter()
        .map(String::as_str)
        .filter(|host| !dns_name_permitted(constraints, host))
        .collect();
    if !uncovered.is_empty() {
        tracing::warn!(
            hosts = ?uncovered,
            "the device CA does not permit every routed host, so this launch signs with a \
             per-session CA"
        );
        return None;
    }
    Some(ca)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_proxy_ca_custody::KeyringCaKeyStore;

    fn store() -> Arc<dyn CaKeyStore> {
        Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store"))
    }

    #[test]
    fn device_ca_keeps_its_key_only_in_the_store_and_covers_intercepted_hosts() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = device_ca_dir(temp.path());
        let store = store();
        let state = device_ca_state(&dir, store.clone());
        let (created, generated) = state.load_or_generate(&[]).expect("create");
        assert!(generated);
        assert!(!state.key_path().exists(), "no key file is written");
        assert!(store.contains(&created.metadata().sha256).expect("contains"));
        let inspected = crate::remote::ca::inspect(created.cert_pem()).expect("inspect");
        crate::remote::ca::require_name_constrained(&inspected, &[]).expect("name-constrained");

        let hosts = vec![
            "api.anthropic.com".to_string(),
            "api.openai.com".to_string(),
        ];
        let loaded = load_for_launch_with(&dir, store.clone(), &hosts).expect("usable");
        assert_eq!(loaded.metadata().sha256, created.metadata().sha256);
        // A host outside the constraints falls back to a per-session CA.
        assert!(load_for_launch_with(&dir, store.clone(), &["example.com".to_string()]).is_none());
        // A key missing from the store falls back too.
        store.remove(&created.metadata().sha256).expect("remove");
        assert!(load_for_launch_with(&dir, store, &hosts).is_none());
    }

    #[test]
    fn a_missing_device_ca_falls_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        assert!(load_for_launch_with(&device_ca_dir(temp.path()), store(), &[]).is_none());
    }
}
