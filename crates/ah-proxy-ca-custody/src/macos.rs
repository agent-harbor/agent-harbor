// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The macOS Keychain as a [`CaKeyStore`] (RLP-AREQ3).
//!
//! The key is a generic password in the login keychain (the legacy keychain
//! the chat-history master key uses), created with a trusted-application
//! access list of the Agent Harbor binaries that use it
//! ([`ah_macos_keychain::Keychain::add_generic_password`]). Every call runs on
//! a keystore worker thread with a bounded wait; with
//! [`KeystoreInteraction::NotAllowed`] the Keychain shows no dialog and an
//! item this build is not trusted for is refused at once.

use std::path::PathBuf;

use ah_macos_keychain::{ItemAccess, Keychain, KeychainError};
use zeroize::Zeroizing;

use crate::{
    BuildPartition, CA_KEY_LABEL, CA_KEY_SERVICE, CaKeyStore, CaKeyStoreError, CustodyPlatform,
    FIX_PROXY_TRUST_COMMAND, KeyAccess, KeystoreInteraction, ListedApplication, bounded,
    confirm_read_back,
};

/// A [`CaKeyStore`] in the login keychain, or (tests) in a keychain file.
#[derive(Debug, Clone)]
pub struct MacKeychainCaKeyStore {
    /// `None`: the login keychain (default keychain and search list).
    keychain_path: Option<PathBuf>,
    /// The access list of new items, and what [`CaKeyStore::access`]
    /// expects.
    trusted_apps: Vec<PathBuf>,
    interaction: KeystoreInteraction,
}

impl MacKeychainCaKeyStore {
    /// The login keychain.
    pub fn login(trusted_apps: Vec<PathBuf>, interaction: KeystoreInteraction) -> Self {
        Self {
            keychain_path: None,
            trusted_apps,
            interaction,
        }
    }

    /// The keychain file at `path` (tests: a throwaway keychain the test
    /// created and unlocked).
    pub fn at_path(
        path: PathBuf,
        trusted_apps: Vec<PathBuf>,
        interaction: KeystoreInteraction,
    ) -> Self {
        Self {
            keychain_path: Some(path),
            trusted_apps,
            interaction,
        }
    }

    fn keychain(&self) -> Result<Keychain, CaKeyStoreError> {
        match &self.keychain_path {
            None => Ok(Keychain::default_keychain()),
            Some(path) => Keychain::open(path).map_err(|error| map_error(&error)),
        }
    }

    /// The key of `fingerprint`: its item, or the staged copy that an
    /// interrupted [`Self::put_now`] left as the only one.
    fn get_now(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        let keychain = self.keychain()?;
        match read_account(&keychain, fingerprint)? {
            Some(key) => Ok(Some(key)),
            None => read_account(&keychain, &staged_account(fingerprint)),
        }
    }

    /// Store `key_pem` as `fingerprint`'s item, with this store's access
    /// list, replacing any item there.
    ///
    /// The Keychain has no atomic replace: an update keeps the old access
    /// list, and the point of storing is a correct one, so the item is
    /// deleted and added again. A copy is staged first, under a second
    /// account with the same access list ([`crate::STAGED_ACCOUNT_SUFFIX`]),
    /// so an interruption between the delete and the add leaves a readable
    /// key ([`Self::get_now`] falls back to it) instead of none. The staged
    /// copy is removed once the item reads back, and kept if the item may be
    /// gone. Only this store's binaries are on either item's access list, so
    /// staging widens nobody's access (RLP-AREQ3).
    fn put_now(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        let keychain = self.keychain()?;
        let staged = staged_account(fingerprint);
        // A staged copy left by an earlier interrupted call: replaced.
        keychain
            .delete_generic_password(CA_KEY_SERVICE, &staged)
            .map_err(|error| map_error(&error))?;
        keychain
            .add_generic_password(
                CA_KEY_SERVICE,
                &staged,
                CA_KEY_LABEL,
                key_pem.as_bytes(),
                &self.trusted_apps,
            )
            .map_err(|error| map_error(&error))?;
        confirm_read_back(STORE, read_account(&keychain, &staged)?, key_pem)?;
        let replaced = keychain
            .delete_generic_password(CA_KEY_SERVICE, fingerprint)
            .map_err(|error| map_error(&error))
            .and_then(|_| {
                keychain
                    .add_generic_password(
                        CA_KEY_SERVICE,
                        fingerprint,
                        CA_KEY_LABEL,
                        key_pem.as_bytes(),
                        &self.trusted_apps,
                    )
                    .map_err(|error| map_error(&error))
            })
            .and_then(|()| {
                confirm_read_back(STORE, read_account(&keychain, fingerprint)?, key_pem)
            });
        // The staged copy goes once the item is known to be there (replaced,
        // or never deleted because the delete was refused); otherwise it may
        // be the only copy of the key, and stays.
        let item_there = replaced.is_ok()
            || matches!(
                keychain.generic_password_access(CA_KEY_SERVICE, fingerprint, &[]),
                Ok(Some(_))
            );
        if item_there {
            let _ = keychain.delete_generic_password(CA_KEY_SERVICE, &staged);
        }
        replaced
    }

    fn remove_now(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let keychain = self.keychain()?;
        let removed = keychain
            .delete_generic_password(CA_KEY_SERVICE, fingerprint)
            .map_err(|error| map_error(&error))?;
        let staged = keychain
            .delete_generic_password(CA_KEY_SERVICE, &staged_account(fingerprint))
            .map_err(|error| map_error(&error))?;
        Ok(removed || staged)
    }

    /// The access list of `fingerprint`'s item, or of its staged copy when
    /// only that is left.
    fn access_now(&self, fingerprint: &str) -> Result<Option<ItemAccess>, CaKeyStoreError> {
        let keychain = self.keychain()?;
        match keychain
            .generic_password_access(CA_KEY_SERVICE, fingerprint, &self.trusted_apps)
            .map_err(|error| map_error(&error))?
        {
            Some(access) => Ok(Some(access)),
            None => keychain
                .generic_password_access(
                    CA_KEY_SERVICE,
                    &staged_account(fingerprint),
                    &self.trusted_apps,
                )
                .map_err(|error| map_error(&error)),
        }
    }

    fn run<T, F>(&self, call: F) -> Result<T, CaKeyStoreError>
    where
        T: Clone + Send + 'static,
        F: FnOnce(Self) -> Result<T, CaKeyStoreError> + Send + 'static,
    {
        let this = self.clone();
        bounded(STORE, self.interaction, move || call(this))
    }
}

/// The account of `fingerprint`'s staged copy ([`MacKeychainCaKeyStore::put_now`]).
fn staged_account(fingerprint: &str) -> String {
    format!("{fingerprint}{}", crate::STAGED_ACCOUNT_SUFFIX)
}

/// The secret of the CA key item under `account`, as PEM text.
fn read_account(
    keychain: &Keychain,
    account: &str,
) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
    let secret = keychain
        .find_generic_password(CA_KEY_SERVICE, account)
        .map_err(|error| map_error(&error))?;
    secret
        .map(|bytes| {
            std::str::from_utf8(&bytes)
                .map(|text| Zeroizing::new(text.to_string()))
                .map_err(|_| CaKeyStoreError::Failed {
                    store: STORE,
                    reason: "the stored proxy CA key is not PEM text".to_string(),
                })
        })
        .transpose()
}

const STORE: &str = CustodyPlatform::MacOs.store_name();

fn map_error(error: &KeychainError) -> CaKeyStoreError {
    match error {
        KeychainError::NotAuthorized { .. } => CaKeyStoreError::NotAuthorized {
            store: STORE,
            reason: format!(
                "{error}. Run `{FIX_PROXY_TRUST_COMMAND}` in a terminal of the logged-in session \
                 to restore the key's access list"
            ),
        },
        KeychainError::Unsupported => CaKeyStoreError::Unavailable {
            store: STORE,
            reason: error.to_string(),
        },
        other => CaKeyStoreError::Failed {
            store: STORE,
            reason: other.to_string(),
        },
    }
}

impl CaKeyStore for MacKeychainCaKeyStore {
    fn store_name(&self) -> &'static str {
        STORE
    }

    fn get(&self, fingerprint: &str) -> Result<Option<Zeroizing<String>>, CaKeyStoreError> {
        let fingerprint = fingerprint.to_string();
        self.run(move |this| this.get_now(&fingerprint))
    }

    fn contains(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        // Reading the access list decrypts nothing, so it never prompts.
        let fingerprint = fingerprint.to_string();
        Ok(self.run(move |this| this.access_now(&fingerprint))?.is_some())
    }

    fn put(&self, fingerprint: &str, key_pem: &str) -> Result<(), CaKeyStoreError> {
        let fingerprint = fingerprint.to_string();
        let key_pem = Zeroizing::new(key_pem.to_string());
        self.run(move |this| this.put_now(&fingerprint, &key_pem))
    }

    fn remove(&self, fingerprint: &str) -> Result<bool, CaKeyStoreError> {
        let fingerprint = fingerprint.to_string();
        self.run(move |this| this.remove_now(&fingerprint))
    }

    fn access(&self, fingerprint: &str) -> Result<KeyAccess, CaKeyStoreError> {
        let fingerprint = fingerprint.to_string();
        let expected = self.trusted_apps.clone();
        match self.run(move |this| this.access_now(&fingerprint))? {
            // A missing item has no access list to be wrong; the caller
            // reports the key as missing.
            None => Ok(KeyAccess::Restricted),
            Some(ItemAccess::AnyApplication) => Ok(KeyAccess::AnyApplication),
            Some(ItemAccess::TrustedApplications(listed)) => {
                // Matched as the Keychain matches: by path, or by the
                // entry's code requirement (a team-signed build's entry
                // admits the team's later builds at their new paths).
                let listed: Vec<ListedApplication> = listed
                    .into_iter()
                    .map(|app| ListedApplication {
                        path: app.path,
                        admits: app.admits,
                    })
                    .collect();
                Ok(KeyAccess::compare_listed(&expected, &listed))
            }
        }
    }

    fn build_partition(&self) -> BuildPartition {
        match ah_macos_keychain::own_keychain_team() {
            Ok(Some(team)) => BuildPartition::Team(team),
            Ok(None) => BuildPartition::ThisBuildOnly,
            Err(error) => BuildPartition::Unknown(error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    //! Against a throwaway keychain file, never the login keychain.
    use super::*;

    struct TempKeychain {
        path: PathBuf,
        keychain: Option<Keychain>,
        _dir: tempfile::TempDir,
    }

    impl TempKeychain {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("ca-custody-test.keychain-db");
            let keychain =
                Keychain::create_unlocked(&path, "test-only").expect("create a keychain");
            Self {
                path,
                keychain: Some(keychain),
                _dir: dir,
            }
        }
    }

    impl Drop for TempKeychain {
        fn drop(&mut self) {
            if let Some(keychain) = self.keychain.take() {
                let _ = keychain.delete();
            }
        }
    }

    fn this_binary() -> PathBuf {
        crate::canonical(&std::env::current_exe().expect("current exe"))
    }

    #[test]
    fn stores_with_the_expected_access_list_and_reads_back() {
        let temp = TempKeychain::new();
        let store = MacKeychainCaKeyStore::at_path(
            temp.path.clone(),
            vec![this_binary()],
            KeystoreInteraction::NotAllowed,
        );
        let fingerprint = "ef".repeat(32);
        assert!(!store.contains(&fingerprint).expect("contains"));
        store.put(&fingerprint, "-----BEGIN PRIVATE KEY-----\ntest\n").expect("put");
        assert!(store.contains(&fingerprint).expect("contains"));
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "-----BEGIN PRIVATE KEY-----\ntest\n"
        );
        assert_eq!(
            store.access(&fingerprint).expect("access"),
            KeyAccess::Restricted
        );
        // Replacing keeps exactly one item, with the new value.
        store.put(&fingerprint, "second").expect("replace");
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "second"
        );
        assert!(store.remove(&fingerprint).expect("remove"));
        assert!(!store.contains(&fingerprint).expect("contains"));
    }

    /// A replace interrupted between deleting the item and adding it again
    /// leaves only the staged copy: the key is still read, and the next
    /// `put` finishes and removes the copy.
    #[test]
    fn an_interrupted_replace_leaves_the_key_readable_from_its_staged_copy() {
        let temp = TempKeychain::new();
        let store = MacKeychainCaKeyStore::at_path(
            temp.path.clone(),
            vec![this_binary()],
            KeystoreInteraction::NotAllowed,
        );
        let fingerprint = "cd".repeat(32);
        let keychain = temp.keychain.as_ref().expect("keychain");
        // The state an interruption leaves: the staged copy alone.
        keychain
            .add_generic_password(
                CA_KEY_SERVICE,
                &staged_account(&fingerprint),
                CA_KEY_LABEL,
                b"KEY",
                &[this_binary()],
            )
            .expect("add the staged copy");
        assert!(store.contains(&fingerprint).expect("contains"));
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "KEY"
        );
        store.put(&fingerprint, "KEY").expect("finish the replace");
        assert!(
            keychain
                .generic_password_access(CA_KEY_SERVICE, &staged_account(&fingerprint), &[])
                .expect("access")
                .is_none(),
            "the staged copy is removed"
        );
        assert_eq!(
            store.get(&fingerprint).expect("get").expect("present").as_str(),
            "KEY"
        );
        assert!(store.remove(&fingerprint).expect("remove"));
        assert!(!store.contains(&fingerprint).expect("contains"));
    }

    /// `ah health`'s "key ACL wrong": an item another installation created
    /// (its access list names other binaries) is reported, and this binary
    /// cannot read it without a dialog.
    #[test]
    fn an_item_of_other_binaries_reports_a_wrong_access_list() {
        let temp = TempKeychain::new();
        let fingerprint = "12".repeat(32);
        let foreign = MacKeychainCaKeyStore::at_path(
            temp.path.clone(),
            vec![PathBuf::from("/usr/bin/true")],
            KeystoreInteraction::NotAllowed,
        );
        // Created directly: `put` reads back, which this binary may not.
        temp.keychain
            .as_ref()
            .expect("keychain")
            .add_generic_password(
                CA_KEY_SERVICE,
                &fingerprint,
                CA_KEY_LABEL,
                b"k",
                &[PathBuf::from("/usr/bin/true")],
            )
            .expect("add");
        assert_eq!(
            foreign.access(&fingerprint).expect("access"),
            KeyAccess::Restricted
        );
        let ours = MacKeychainCaKeyStore::at_path(
            temp.path.clone(),
            vec![this_binary()],
            KeystoreInteraction::NotAllowed,
        );
        let access = ours.access(&fingerprint).expect("access");
        assert!(access.problem().is_some(), "{access:?}");
        let refused = ours.get(&fingerprint).expect_err("not on the access list");
        assert!(
            matches!(refused, CaKeyStoreError::NotAuthorized { .. }),
            "{refused}"
        );
        // The repair re-creates the item with this installation's list.
        // Deleting an item whose access list does not name this binary may
        // itself need the user's approval (the repair command allows the
        // dialog); without a dialog it is either done or refused, never
        // anything else.
        match ours.remove(&fingerprint) {
            Ok(_) => {
                ours.put(&fingerprint, "k").expect("re-create");
                assert_eq!(
                    ours.access(&fingerprint).expect("access"),
                    KeyAccess::Restricted
                );
            }
            Err(error) => assert!(
                matches!(error, CaKeyStoreError::NotAuthorized { .. }),
                "{error}"
            ),
        }
    }
}
