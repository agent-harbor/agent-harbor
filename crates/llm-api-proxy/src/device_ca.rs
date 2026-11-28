// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The local capture proxy's persistent **device CA** (macOS).
//!
//! Normative text: `specs/Remote-LLM-Proxy-Trust.md` § CA trust and key
//! custody ("The CAs", RLP-AREQ2 and RLP-AREQ3) and § Keychain access after
//! an upgrade (decision Q108). Go-based agents verify TLS only against the
//! macOS trust settings, so a CA made per session can never be trusted by
//! them; one persistent CA can, once, at installation. It is
//! name-constrained to the intercepted provider hosts
//! ([`crate::remote::ca::name_constraints_for`] with no public names), its
//! certificate lives in `<llm-proxy state dir>/device-ca/` (`ca.pem`,
//! `ca.json`) and its key in the Keychain, never in a file.
//!
//! Only `ah health fix-proxy-trust` (and the installer through it) creates or
//! replaces the device CA. A launch only reads it:
//!
//! - **`ah` reads the key, the proxy does not** (Q108). A Keychain item is
//!   released without a dialog only to a binary in its partition list,
//!   which holds the binary that created it (`ah`), so `llm-api-proxy` on
//!   the access list is not enough. `ah` reads the key with the Keychain's
//!   dialogs off ([`load_for_launch_with`]) and hands it to
//!   `raw-tls-mitm-launch --device-ca-key-fifo` on a pre-filled pipe
//!   ([`create_key_fifo`], [`read_key_fifo`]).
//! - **A device CA that exists but cannot be used** is reported with the
//!   cause and the repair ([`unusable_reason`]). `ah` refuses the launch of
//!   an agent that verifies only against the system trust settings (`agy`),
//!   before the agent starts: a per-session CA cannot serve it. Any other
//!   agent is told and signs with a per-session CA, which it trusts through
//!   its process environment. The proxy refuses a launch whose handed-over
//!   key does not load.
//! - A device CA that does not permit every routed host still falls back to
//!   a per-session CA, with a warning.
//!
//! On other platforms the local proxy keeps its per-session CA, whose key
//! never leaves the proxy process.

use std::path::{Path, PathBuf};
use std::sync::Arc;

#[cfg(unix)]
use ah_proxy_ca_custody::HandedOverCaKey;
use ah_proxy_ca_custody::{
    CaKeyStore, CaKeyStoreError, CustodyPlatform, FIX_PROXY_TRUST_COMMAND, KeystoreInteraction,
    key_users,
};
#[cfg(unix)]
use zeroize::Zeroizing;

use crate::remote::state::{CaStateError, dns_name_permitted};
use crate::remote::{CaStateDir, ProxyCa};

/// The device CA's directory under the LLM proxy state directory.
pub const DEVICE_CA_DIR_NAME: &str = "device-ca";

/// The device CA's common name.
pub const DEVICE_CA_COMMON_NAME: &str = "Agent Harbor Local LLM Proxy CA";

/// The second, narrowly-scoped CA's directory under the LLM proxy state
/// directory (decision Q113, "per-host CA selection"): sibling of
/// [`DEVICE_CA_DIR_NAME`], never inside it, so the two CAs' files (and OS
/// store entries, keyed by their own distinct fingerprints) never collide.
pub const SECOND_CA_DIR_NAME: &str = "second-ca";

/// The second CA's common name.
pub const SECOND_CA_COMMON_NAME: &str = "Agent Harbor Local LLM Proxy Second CA";

/// The prefix of the private directory the key's pipe is created in.
pub const KEY_FIFO_DIR_PREFIX: &str = ".device-ca-key-";

/// The key pipe's file name inside that directory.
pub const KEY_FIFO_NAME: &str = "key";

/// How long the proxy waits for the key on its pipe. `ah` fills the pipe
/// before it starts the proxy, so the key is there at once; the bound only
/// keeps a broken hand-off from holding the launch.
pub const KEY_FIFO_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// The largest key payload line (a PKCS#8 P-256 or RSA-4096 key in PEM with
/// its fingerprint fits several times over). The key pipe is Unix-only.
#[cfg(unix)]
const MAX_KEY_PAYLOAD_BYTES: usize = 8000;

/// Whether `platform` uses a persistent device CA for the local proxy.
pub const fn platform_uses_device_ca(platform: CustodyPlatform) -> bool {
    matches!(platform, CustodyPlatform::MacOs)
}

/// Whether this process uses the device CA: on macOS, or (test harnesses,
/// debug builds only) while the simulated Keychain stands in for the macOS
/// one ([`ah_proxy_ca_custody::simulated_keychain_active`]).
pub fn device_ca_enabled() -> bool {
    platform_uses_device_ca(CustodyPlatform::current())
        || ah_proxy_ca_custody::simulated_keychain_active()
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

/// `<llm_proxy_state_dir>/second-ca`.
pub fn second_ca_dir(llm_proxy_state_dir: &Path) -> PathBuf {
    llm_proxy_state_dir.join(SECOND_CA_DIR_NAME)
}

/// The second CA's directory (decision Q113, "per-host CA selection"): the
/// same custody machinery as [`device_ca_state`] (key store, key-file
/// fallback, atomic rotation) but scoped to
/// [`ah_domain_types::remote_proxy_second_ca_hosts`] instead of the fleet's
/// intercepted hosts, so a leaked second-CA key impersonates nothing the
/// device CA covers.
pub fn second_ca_state(dir: impl Into<PathBuf>, store: Arc<dyn CaKeyStore>) -> CaStateDir {
    CaStateDir::new(dir)
        .with_common_name(SECOND_CA_COMMON_NAME)
        .with_key_store(store, false)
        .with_scoped_hosts(ah_domain_types::remote_proxy_second_ca_hosts().collect::<Vec<_>>())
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

/// Why the device CA cannot be used, and what makes it usable again
/// (decision Q108): "the local LLM proxy's device CA cannot be used: …".
/// The caller says what the launch does about it: refuses it when the agent
/// verifies only against the system trust settings, signs with a
/// per-session CA otherwise.
pub fn unusable_reason(error: &CaStateError) -> String {
    const PREFIX: &str = "the local LLM proxy's device CA cannot be used";
    match error {
        CaStateError::KeyStore {
            source: source @ CaKeyStoreError::NotAuthorized { .. },
            ..
        } => format!(
            "{PREFIX}: this build of Agent Harbor may not read the device CA's private key \
             without an approval ({source}). The key's Keychain item is bound to the build that \
             created or last approved it, and every new build of an ad-hoc-signed `ah` (each Nix \
             pin bump) is a new application to the Keychain. To approve this build once, run \
             `{FIX_PROXY_TRUST_COMMAND}` in a terminal at the Mac's screen (or over Screen \
             Sharing; an SSH session cannot answer the Keychain's dialog) and choose \"Always \
             Allow\"; later launches of this build then read the key without a prompt"
        ),
        other => format!("{PREFIX}: {other}. Run `{FIX_PROXY_TRUST_COMMAND}` to repair it"),
    }
}

/// The device CA for a launch whose listener serves `hosts`, with its key
/// from `store`: `Ok(Some)` when it loads and permits every host;
/// `Ok(None)` (with a warning) when it does not permit every host, so the
/// launch signs with a per-session CA; an error, [`unusable_reason`]'s
/// message, when it cannot be loaded at all (its key is not readable without
/// a dialog, is missing, or the directory is inconsistent).
pub fn load_for_launch_with(
    dir: &Path,
    store: Arc<dyn CaKeyStore>,
    hosts: &[String],
) -> Result<Option<ProxyCa>, String> {
    let ca = device_ca_state(dir, store).load(&[]).map_err(|error| unusable_reason(&error))?;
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
             per-session CA; agents that verify only against the system trust settings will \
             refuse it. Run `{FIX_PROXY_TRUST_COMMAND}`"
        );
        return Ok(None);
    }
    Ok(Some(ca))
}

/// [`load_for_launch_with`] reading the key from this process's own
/// Keychain access, with no dialog, and falling back to a per-session CA
/// (`None`, with a warning) when it cannot: what `raw-tls-mitm-launch
/// --device-ca-dir` does when `ah` did not hand it the key, as an `ah` from
/// before decision Q108 does not. On macOS that read is refused unless this
/// `llm-api-proxy` created the item, so such a launch signs with a
/// per-session CA, as it always did.
pub fn load_for_launch(dir: &Path, hosts: &[String]) -> Option<ProxyCa> {
    match load_for_launch_with(
        dir,
        os_key_store(KeystoreInteraction::NotAllowed, "ah", &[]),
        hosts,
    ) {
        Ok(ca) => ca,
        Err(reason) => {
            tracing::warn!(
                dir = %dir.display(),
                "{reason}; this launch signs with a per-session CA"
            );
            None
        }
    }
}

/// The key pipe's payload: one JSON line, `{"sha256": …, "key_pem": …}`,
/// zeroed when dropped. Rendered piece by piece, so no unscrubbed copy of
/// the key is left behind.
#[cfg(unix)]
fn key_payload_line(ca: &ProxyCa) -> Result<Zeroizing<String>, String> {
    let quoted = |value: &str| -> Result<Zeroizing<String>, String> {
        serde_json::to_string(value)
            .map(Zeroizing::new)
            .map_err(|_| "the device CA key is not JSON text".to_string())
    };
    let mut line = Zeroizing::new(String::with_capacity(MAX_KEY_PAYLOAD_BYTES + 1));
    line.push_str("{\"sha256\":");
    line.push_str(&quoted(&ca.metadata().sha256)?);
    line.push_str(",\"key_pem\":");
    line.push_str(&quoted(ca.key_pem())?);
    line.push('}');
    if line.len() > MAX_KEY_PAYLOAD_BYTES {
        return Err(format!(
            "the device CA key exceeds {MAX_KEY_PAYLOAD_BYTES} bytes"
        ));
    }
    line.push('\n');
    Ok(line)
}

/// `ah`'s half of the key hand-off: a pipe under the launch's output
/// directory `out_dir`, already holding `ca`'s key
/// ([`crate::secret_fifo::create`]). Returns its path, for
/// `raw-tls-mitm-launch --device-ca-key-fifo`.
#[cfg(unix)]
pub fn create_key_fifo(out_dir: &Path, ca: &ProxyCa) -> std::io::Result<PathBuf> {
    let line = key_payload_line(ca)
        .map_err(|reason| std::io::Error::new(std::io::ErrorKind::InvalidInput, reason))?;
    crate::secret_fifo::create(out_dir, KEY_FIFO_DIR_PREFIX, KEY_FIFO_NAME, line.as_bytes())
}

/// The proxy's half: the key `ah` handed over on the pipe at `path`
/// ([`create_key_fifo`]), as a store holding that one key.
#[cfg(unix)]
pub async fn read_key_fifo(path: &Path) -> Result<HandedOverCaKey, String> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Payload {
        sha256: String,
        key_pem: String,
    }
    let parsed = crate::secret_fifo::read(path, "device CA key", KEY_FIFO_READ_TIMEOUT, |bytes| {
        match crate::secret_fifo::first_line(bytes, MAX_KEY_PAYLOAD_BYTES) {
            crate::secret_fifo::Frame::Complete(line) => crate::secret_fifo::Frame::Complete(
                serde_json::from_slice::<Payload>(line)
                    .map_err(|_| "the device CA key payload is not the expected JSON".to_string()),
            ),
            crate::secret_fifo::Frame::TooLarge => crate::secret_fifo::Frame::TooLarge,
            crate::secret_fifo::Frame::Incomplete => crate::secret_fifo::Frame::Incomplete,
        }
    })
    .await
    .and_then(|parsed| parsed)
    .map_err(|detail| format!("the device CA key pipe {}: {detail}", path.display()))?;
    let Payload { sha256, key_pem } = parsed;
    Ok(HandedOverCaKey::new(sha256, Zeroizing::new(key_pem)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_proxy_ca_custody::KeyringCaKeyStore;

    fn store() -> Arc<dyn CaKeyStore> {
        Arc::new(KeyringCaKeyStore::in_memory("the test store").expect("store"))
    }

    fn hosts() -> Vec<String> {
        vec![
            "api.anthropic.com".to_string(),
            "api.openai.com".to_string(),
        ]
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

        let loaded = load_for_launch_with(&dir, store.clone(), &hosts())
            .expect("usable")
            .expect("covers the hosts");
        assert_eq!(loaded.metadata().sha256, created.metadata().sha256);
        // A host outside the constraints falls back to a per-session CA.
        assert!(
            load_for_launch_with(&dir, store.clone(), &["example.com".to_string()])
                .expect("usable")
                .is_none()
        );
        // A key missing from the store is an error naming the repair.
        store.remove(&created.metadata().sha256).expect("remove");
        let reason = load_for_launch_with(&dir, store, &hosts()).expect_err("unusable");
        assert!(reason.contains(FIX_PROXY_TRUST_COMMAND), "{reason}");
        assert!(reason.contains("device CA cannot be used"), "{reason}");
    }

    /// Decision Q113 ("per-host CA selection"): the second CA fits the exact
    /// same custody mechanism as the device CA (same [`CaKeyStore`] trait,
    /// same atomic state-directory files, same rotation), just scoped to
    /// [`ah_domain_types::REMOTE_PROXY_AGY_UNLEASH_HOST`] instead of the
    /// fleet's intercepted hosts — and the two CAs' keys live under distinct
    /// fingerprints in the SAME store without colliding. This exercises the
    /// real read/rotate path (via the mock `keyring_core` store), not just
    /// that it compiles.
    #[test]
    fn second_ca_shares_the_device_cas_custody_mechanism_without_colliding() {
        let temp = tempfile::tempdir().expect("tempdir");
        let store = store();

        let device_dir = device_ca_dir(temp.path());
        let device_state = device_ca_state(&device_dir, store.clone());
        let (device, device_generated) = device_state.load_or_generate(&[]).expect("device CA");
        assert!(device_generated);

        let second_dir = second_ca_dir(temp.path());
        let second_state = second_ca_state(&second_dir, store.clone());
        let (second, second_generated) = second_state.load_or_generate(&[]).expect("second CA");
        assert!(second_generated);

        // Distinct directories, distinct keys, distinct fingerprints, but
        // the SAME store holds both without a key file ever touching disk.
        assert_ne!(device_dir, second_dir);
        assert_ne!(device.metadata().sha256, second.metadata().sha256);
        assert_ne!(device.key_pem(), second.key_pem());
        assert!(!device_state.key_path().exists());
        assert!(!second_state.key_path().exists());
        assert!(store.contains(&device.metadata().sha256).expect("contains device"));
        assert!(store.contains(&second.metadata().sha256).expect("contains second"));

        // The second CA is scoped to exactly agy's Unleash host...
        let inspected = crate::remote::ca::inspect(second.cert_pem()).expect("inspect");
        crate::remote::ca::require_name_constrained_scoped(
            &inspected,
            &ah_domain_types::remote_proxy_second_ca_hosts().collect::<Vec<_>>(),
            &[],
        )
        .expect("second CA passes its own scoped check");
        // ...and the fleet-scoped check refuses it: a second CA can never be
        // loaded in place of the device CA.
        assert!(
            crate::remote::ca::require_name_constrained(&inspected, &[]).is_err(),
            "the second CA must not pass the fleet-scoped check"
        );

        // Re-loading both from the same store (a fresh process restart)
        // reads back the same keys.
        let reloaded_device =
            device_ca_state(&device_dir, store.clone()).load(&[]).expect("reload");
        assert_eq!(reloaded_device.key_pem(), device.key_pem());
        let reloaded_second =
            second_ca_state(&second_dir, store.clone()).load(&[]).expect("reload");
        assert_eq!(reloaded_second.key_pem(), second.key_pem());

        // Rotating the second CA replaces its key and certificate without
        // touching the device CA's, through the exact same `rotate` path the
        // fleet CA uses.
        let rotated_second = second_state.rotate(&[]).expect("rotate second CA");
        assert_ne!(rotated_second.metadata().sha256, second.metadata().sha256);
        assert!(
            rotated_second.metadata().rotated_at > second.metadata().rotated_at,
            "rotation timestamp moves forward"
        );
        assert!(
            !store.contains(&second.metadata().sha256).expect("old key gone"),
            "the replaced second-CA key is removed from the store"
        );
        assert!(store.contains(&rotated_second.metadata().sha256).expect("new key present"));
        let reloaded_device_after = device_ca_state(&device_dir, store).load(&[]).expect("reload");
        assert_eq!(
            reloaded_device_after.key_pem(),
            device.key_pem(),
            "rotating the second CA must not disturb the device CA"
        );
    }

    #[test]
    fn a_missing_device_ca_is_unusable_and_the_legacy_path_falls_back() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = device_ca_dir(temp.path());
        let reason = load_for_launch_with(&dir, store(), &[]).expect_err("unusable");
        assert!(reason.contains(FIX_PROXY_TRUST_COMMAND), "{reason}");
        // A proxy started without the key (an `ah` from before Q108) keeps
        // signing with a per-session CA.
        assert!(load_for_launch(&dir, &[]).is_none());
    }

    /// The upgrade defect through the launch path: a device CA whose key
    /// item is bound to another build (the simulated Keychain models macOS)
    /// is reported with the cause and the approval it needs, at once and
    /// without a dialog.
    #[cfg(debug_assertions)]
    #[test]
    fn a_key_bound_to_another_build_refuses_the_launch_with_the_cause_and_the_fix() {
        use ah_proxy_ca_custody::simulated_keychain::{SimulatedKeychainCaKeyStore, State};
        let temp = tempfile::tempdir().expect("tempdir");
        let keychain = temp.path().join("keychain.json");
        let build_a = temp.path().join("store-a/bin/ah");
        let build_b = temp.path().join("store-b/bin/ah");
        for (path, contents) in [(&build_a, b"build A"), (&build_b, b"build B")] {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::write(path, contents).expect("write");
        }
        let as_build = |build: &Path, interaction| -> Arc<dyn CaKeyStore> {
            Arc::new(SimulatedKeychainCaKeyStore::new(
                &keychain,
                build,
                vec![build.to_path_buf()],
                interaction,
            ))
        };
        let dir = device_ca_dir(temp.path());
        device_ca_state(&dir, as_build(&build_a, KeystoreInteraction::Allowed))
            .load_or_generate(&[])
            .expect("build A creates the device CA");
        assert!(
            load_for_launch_with(
                &dir,
                as_build(&build_a, KeystoreInteraction::NotAllowed),
                &hosts()
            )
            .expect("A's own launch")
            .is_some()
        );
        let started = std::time::Instant::now();
        let refusal = load_for_launch_with(
            &dir,
            as_build(&build_b, KeystoreInteraction::NotAllowed),
            &hosts(),
        )
        .expect_err("B may not read the key");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
        for needle in [
            "device CA cannot be used",
            "may not read the device CA's private key without an approval",
            "Always Allow",
            "at the Mac's screen",
            FIX_PROXY_TRUST_COMMAND,
        ] {
            assert!(refusal.contains(needle), "{needle:?} in {refusal}");
        }
        assert_eq!(State::load(&keychain).expect("state").dialogs(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn the_key_handed_over_on_the_pipe_loads_the_device_ca_without_the_keychain() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = device_ca_dir(temp.path());
        let (created, _) = device_ca_state(&dir, store()).load_or_generate(&[]).expect("create");
        let out_dir = temp.path().join("out");
        let fifo = create_key_fifo(&out_dir, &created).expect("hand over");
        let handed = read_key_fifo(&fifo).await.expect("read the key");
        assert!(!fifo.exists(), "the pipe is unlinked once read");
        let loaded = load_for_launch_with(&dir, Arc::new(handed), &hosts())
            .expect("usable")
            .expect("covers the hosts");
        assert_eq!(loaded.metadata().sha256, created.metadata().sha256);
        assert_eq!(loaded.key_pem(), created.key_pem());
        assert!(!format!("{loaded:?}").contains(created.key_pem()));
    }

    /// A key that is not the certificate's (another CA's, after a race with
    /// a repair) is refused by the state directory's own check.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_handed_over_key_of_another_ca_is_refused() {
        let temp = tempfile::tempdir().expect("tempdir");
        let dir = device_ca_dir(temp.path());
        let (created, _) = device_ca_state(&dir, store()).load_or_generate(&[]).expect("create");
        let other_dir = temp.path().join("other");
        let (other, _) =
            device_ca_state(&other_dir, store()).load_or_generate(&[]).expect("another CA");
        let handed = HandedOverCaKey::new(
            created.metadata().sha256.clone(),
            Zeroizing::new(other.key_pem().to_string()),
        );
        let refusal = load_for_launch_with(&dir, Arc::new(handed), &hosts()).expect_err("refused");
        assert!(refusal.contains("not the key of ca.pem"), "{refusal}");
        assert!(!refusal.contains(other.key_pem()), "{refusal}");
    }
}
