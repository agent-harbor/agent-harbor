// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The negative control's Secret Service client: store an item, and read it
//! back from any process of the user.
//!
//! The [Secret Service API](https://specifications.freedesktop.org/secret-service-spec/latest/)
//! has no notion of the requesting application: once a collection is
//! unlocked, `SearchItems` and `GetSecret` answer every client of the session
//! bus. The read here never calls `Unlock`, so it can never show a prompt; an
//! item that is readable through it was readable silently.
//!
//! These functions refuse to run without an explicit `DBUS_SESSION_BUS_ADDRESS`
//! (zbus would otherwise fall back to `$XDG_RUNTIME_DIR/bus`, the real session
//! bus) and refuse the conventional address of the real session bus, so a
//! probe cannot reach the user's real keyring by mistake.

use std::collections::HashMap;
use std::time::Duration;

use secret_service::{EncryptionType, SecretService};

/// How long any Secret Service call may take.
const TIMEOUT: Duration = Duration::from_secs(20);

/// What a read found. `Debug` never shows the secret.
pub enum ReadOutcome {
    /// The secret, read without a prompt.
    Read(zeroize::Zeroizing<Vec<u8>>),
    /// A matching item exists only in a locked collection (reading it would
    /// need an unlock prompt).
    LockedOnly,
    /// No matching item.
    NotFound,
}

impl std::fmt::Debug for ReadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Read(secret) => write!(f, "Read(<{} bytes>)", secret.len()),
            Self::LockedOnly => f.write_str("LockedOnly"),
            Self::NotFound => f.write_str("NotFound"),
        }
    }
}

/// The private bus the caller pointed `DBUS_SESSION_BUS_ADDRESS` at, or why it
/// may not be used.
pub fn private_bus_address() -> Result<String, String> {
    let address = std::env::var("DBUS_SESSION_BUS_ADDRESS")
        .map_err(|_| "DBUS_SESSION_BUS_ADDRESS is not set; refusing to guess a bus".to_string())?;
    let real = format!("unix:path=/run/user/{}/bus", super::sys::effective_uid());
    if address == real || address.starts_with(&format!("{real},")) {
        return Err("DBUS_SESSION_BUS_ADDRESS is the real session bus; refusing".to_string());
    }
    Ok(address)
}

/// Store `secret` under `attributes` in the default collection.
pub fn store(attributes: &[(&str, &str)], label: &str, secret: &[u8]) -> Result<(), String> {
    private_bus_address()?;
    run(async {
        let service = connect().await?;
        let collection = service
            .get_default_collection()
            .await
            .map_err(|error| format!("no default collection: {error}"))?;
        let attributes: HashMap<&str, &str> = attributes.iter().copied().collect();
        collection
            .create_item(label, attributes, secret, true, "application/octet-stream")
            .await
            .map_err(|error| format!("cannot create the item: {error}"))?;
        Ok(())
    })
}

/// Read the item matching `attributes`, without ever unlocking anything.
pub fn read(attributes: &[(&str, &str)]) -> Result<ReadOutcome, String> {
    private_bus_address()?;
    run(async {
        let service = connect().await?;
        let attributes: HashMap<&str, &str> = attributes.iter().copied().collect();
        let found = service
            .search_items(attributes)
            .await
            .map_err(|error| format!("search failed: {error}"))?;
        let Some(item) = found.unlocked.first() else {
            return Ok(if found.locked.is_empty() {
                ReadOutcome::NotFound
            } else {
                ReadOutcome::LockedOnly
            });
        };
        let secret = item
            .get_secret()
            .await
            .map_err(|error| format!("cannot read the item: {error}"))?;
        Ok(ReadOutcome::Read(zeroize::Zeroizing::new(secret)))
    })
}

async fn connect() -> Result<SecretService<'static>, String> {
    match SecretService::connect(EncryptionType::Dh).await {
        Ok(service) => Ok(service),
        Err(dh_error) => SecretService::connect(EncryptionType::Plain)
            .await
            .map_err(|error| format!("cannot open a session: {error} (encrypted: {dh_error})")),
    }
}

fn run<T>(future: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("cannot start a runtime: {error}"))?;
    runtime.block_on(async {
        tokio::time::timeout(TIMEOUT, future).await.map_err(|_| {
            format!(
                "the Secret Service did not answer within {}s",
                TIMEOUT.as_secs()
            )
        })?
    })
}
