// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Which backend a declaration names.
//!
//! A starting-point definition declares its cache backend by an id
//! (`[starting-points.<name>.cache] backend = "reprobuild"`); absent, the
//! backend Agent Harbor ships for the declared mode is used. A backend from
//! another project is **registered** by whoever composes the program (the
//! executor's binary), so nothing in Agent Harbor's own crates names it, and
//! a program that registers none runs every starting point on the shipped
//! backends (`specs/Named-Starting-Points.md` § "Selecting a backend").

use crate::backend::CacheBackend;
use crate::protocol::{CacheMode, ErrorCode, ProtocolError};
use std::collections::BTreeMap;
use std::path::Path;

/// Whether `id` is a well-formed backend id: 1 to 64 lowercase letters,
/// digits, `.`, `_` or `-`, starting with a letter. An id is also the name
/// of the backend's store directory, so it is safe as a file name.
pub fn valid_backend_id(id: &str) -> bool {
    let mut chars = id.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && id.len() <= 64
        && chars
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'))
}

/// Opens one backend over a store directory.
pub trait BackendFactory: Send + Sync {
    /// The id a declaration names, and the name the backend's `describe`
    /// reports.
    fn id(&self) -> &str;

    /// The backend of `mode` over the store directory `store` (created if
    /// needed).
    fn open(&self, store: &Path, mode: CacheMode) -> Result<Box<dyn CacheBackend>, ProtocolError>;
}

/// The backends a program has registered, by id.
#[derive(Default)]
pub struct BackendRegistry {
    factories: BTreeMap<String, Box<dyn BackendFactory>>,
}

impl BackendRegistry {
    /// A registry with no backend: every declaration but the default is
    /// refused.
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `factory` under its id. An id that is malformed or already
    /// registered is refused.
    pub fn register(&mut self, factory: Box<dyn BackendFactory>) -> Result<(), ProtocolError> {
        let id = factory.id().to_string();
        if !valid_backend_id(&id) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!("{id:?} is not a backend id (lowercase letters, digits, `.`, `_`, `-`)"),
            ));
        }
        if self.factories.contains_key(&id) {
            return Err(ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!("a backend {id:?} is already registered"),
            ));
        }
        self.factories.insert(id, factory);
        Ok(())
    }

    /// The registered ids, sorted.
    pub fn ids(&self) -> Vec<String> {
        self.factories.keys().cloned().collect()
    }

    /// The factory registered under `id`, or the refusal naming the ids that
    /// are registered.
    pub fn factory(&self, id: &str) -> Result<&dyn BackendFactory, ProtocolError> {
        self.factories.get(id).map(Box::as_ref).ok_or_else(|| {
            let available = self.ids();
            ProtocolError::new(
                ErrorCode::InvalidRequest,
                format!(
                    "the cache backend {id:?} is not registered (registered: {})",
                    if available.is_empty() {
                        "none".to_string()
                    } else {
                        available.join(", ")
                    }
                ),
            )
        })
    }
}
