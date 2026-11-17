// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The payment methods Agent Harbor fills from (APR-AREQ5 of
//! `specs/Interactive-Login-Requests.md`): a card or a bank-transfer template
//! kept in the device vault, named by an id the agent may know and holding
//! details the agent never sees.
//!
//! The store follows [`crate::session_credentials`]: the vault in the daemon's
//! credential registry directory, unlocked with `AH_VAULT_PASSPHRASE` (or
//! `AH_VAULT_PASSPHRASE_FILE`) when the daemon was given one and with the OS
//! keystore otherwise, opened, unlocked
//! and locked again for each operation so no unlocked session outlives it. A
//! payment method is sealed with
//! [`ah_vault::Vault::seal_payment_method`]: the vault's own envelope, local to
//! this device, never in the sync ledger.
//!
//! No message of this module carries a detail of a method.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use ah_approval_surface::PaymentMethod;
use zeroize::Zeroizing;

/// Where Agent Harbor's payment methods are kept.
pub trait PaymentMethods: Send + Sync + std::fmt::Debug {
    /// The method `id`, with its details.
    ///
    /// # Errors
    ///
    /// When there is none, or the store cannot be read.
    fn load(&self, id: &str) -> Result<PaymentMethod, String>;

    /// Keep `method`, replacing any with its id. The method is validated
    /// first (a valid id, a card number that passes the Luhn check, …).
    ///
    /// # Errors
    ///
    /// When it is not valid, or cannot be kept.
    fn store(&self, method: &PaymentMethod) -> Result<(), String>;

    /// Forget the method `id`; `Ok(true)` when one was held.
    ///
    /// # Errors
    ///
    /// When the removal fails.
    fn remove(&self, id: &str) -> Result<bool, String>;
}

/// A shared store.
pub type SharedPaymentMethods = Arc<dyn PaymentMethods>;

/// The production store: payment methods in the device vault.
pub struct VaultPaymentMethods {
    credentials_dir: PathBuf,
    passphrase: Option<Zeroizing<String>>,
    /// The vault's object files are read-modify-written; this process's
    /// writers take turns.
    writes: Mutex<()>,
}

impl std::fmt::Debug for VaultPaymentMethods {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultPaymentMethods")
            .field("credentials_dir", &self.credentials_dir)
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

impl VaultPaymentMethods {
    /// A store over the vault in `credentials_dir`.
    pub fn new(credentials_dir: PathBuf, passphrase: Option<String>) -> Self {
        Self {
            credentials_dir,
            passphrase: passphrase.filter(|p| !p.is_empty()).map(Zeroizing::new),
            writes: Mutex::new(()),
        }
    }

    /// The store of a daemon whose credential registry lives in
    /// `credentials_dir`, with the passphrase from `AH_VAULT_PASSPHRASE`, or the file
    /// `AH_VAULT_PASSPHRASE_FILE` names, if the daemon's environment holds one
    /// (`ah_vault::passphrase_from_environment`).
    pub fn from_environment(credentials_dir: PathBuf) -> Self {
        Self::new(credentials_dir, ah_vault::passphrase_from_environment())
    }

    fn unlocked(&self) -> Result<ah_vault::Vault, String> {
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Err("there is no vault on this device (`ah credentials init`)".to_string());
        }
        match &self.passphrase {
            Some(passphrase) => vault.unlock(passphrase),
            None => vault.unlock_with_method(ah_vault::UnlockMethod::OsKeychain, None),
        }
        .map_err(|error| format!("the vault could not be unlocked: {error}"))?;
        Ok(vault)
    }
}

impl PaymentMethods for VaultPaymentMethods {
    fn load(&self, id: &str) -> Result<PaymentMethod, String> {
        if !ah_approval_surface::payment::valid_method_id(id) {
            return Err(format!("'{id}' is not a valid payment method id"));
        }
        let mut vault = self.unlocked()?;
        let opened = vault.open_payment_method(id);
        vault.lock();
        let bytes = Zeroizing::new(opened.map_err(|error| match error {
            ah_vault::VaultError::ObjectNotFound(_) => {
                format!("the vault holds no payment method '{id}'")
            }
            other => format!("the vault could not be read: {other}"),
        })?);
        // A parse error names a position, never the text.
        let method: PaymentMethod = serde_json::from_slice(&bytes)
            .map_err(|_| format!("the vault's payment method '{id}' is not readable"))?;
        if method.id != id {
            return Err(format!(
                "the vault's payment method '{id}' names another id"
            ));
        }
        Ok(method)
    }

    fn store(&self, method: &PaymentMethod) -> Result<(), String> {
        method.validate()?;
        let bytes = Zeroizing::new(
            serde_json::to_vec(method)
                .map_err(|_| "the payment method cannot be kept".to_string())?,
        );
        let _turn = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vault = self.unlocked()?;
        let sealed = vault
            .seal_payment_method(&method.id, &bytes)
            .map(|_| ())
            .map_err(|error| format!("the vault could not keep it: {error}"));
        vault.lock();
        sealed
    }

    fn remove(&self, id: &str) -> Result<bool, String> {
        if !ah_approval_surface::payment::valid_method_id(id) {
            return Err(format!("'{id}' is not a valid payment method id"));
        }
        let _turn = self.writes.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut vault = ah_vault::Vault::open(&self.credentials_dir);
        if !vault.is_initialized() {
            return Ok(false);
        }
        vault
            .remove_payment_method(id)
            .map_err(|error| format!("the vault could not remove it: {error}"))
    }
}
