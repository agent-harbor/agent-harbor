// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Reprobuild cache backend (`specs/Named-Starting-Points.md`
//! § "The Reprobuild backend"; campaign milestone NSP8).
//!
//! It implements the cache algebra contract of [`ah_cache_algebra`] over
//! `repro`: a repository of the selection is a Reprobuild project, an
//! artifact is the declared outputs of its build together with the key
//! documents that explain its identity, and the identity follows Reprobuild's
//! own cache keys (`repro cache key`, RBC4), not a key computed here.
//!
//! - [`repro`]: the `repro` commands it runs and the documents they print.
//! - [`keys`]: what it keeps of a key document, and what the identity takes
//!   from it.
//! - [`builder`]: [`builder::ReproBuilder`], the [`ah_cache_algebra::reference::Builder`]
//!   the store backend runs, including `compatible`'s explanation from
//!   `repro cache explain`.
//! - [`declaration`]: which projects may declare themselves composable.
//! - [`delivery`]: [`delivery::ReprobuildBackend`], the backend itself, with
//!   the delivery bundles `repro bundle` writes for targets without images
//!   (NSP7).
//!
//! Nothing in Agent Harbor's own crates depends on this one: the backend is
//! selected by a declaration and found through the backend registry, and the
//! default, whole-workspace backend needs no Reprobuild (NSP-AREQ3).

pub mod builder;
pub mod declaration;
pub mod delivery;
pub mod keys;
pub mod repro;

use ah_cache_algebra::protocol::{CacheMode, ProtocolError};
use ah_cache_algebra::reference::StoreBackend;
use builder::{NAME, ReproBuilder};
use delivery::{DeliveryConfig, ReprobuildBackend};
use repro::ReproCli;
use std::path::{Path, PathBuf};

/// How the backend finds and runs `repro`.
#[derive(Clone, Debug)]
pub struct BackendConfig {
    /// The `repro` program: an absolute path, or a bare name looked up on
    /// `PATH`.
    pub repro: String,
    /// The directory `repro` realizes tools into (`REPRO_STORE_ROOT`); by
    /// default one inside the backend's store. A host shares one across its
    /// stores: it is content addressed, and a toolchain is a large download.
    pub repro_store_root: Option<PathBuf>,
    /// `--tool-provisioning` for every graph command (default: each
    /// project's own).
    pub tool_provisioning: Option<String>,
    /// How delivery bundles for targets without images are written.
    pub delivery: DeliveryConfig,
}

impl Default for BackendConfig {
    fn default() -> Self {
        Self {
            repro: "repro".to_string(),
            repro_store_root: None,
            tool_provisioning: None,
            delivery: DeliveryConfig::default(),
        }
    }
}

/// The Reprobuild backend of `mode` over the store directory `store`.
///
/// `mode` is the declaration, already checked
/// ([`declaration::declare_cache_mode`]) by whoever selected it: this
/// constructs the backend asked for and holds it to the laws of the
/// conformance suite either way.
pub fn open(
    config: &BackendConfig,
    store: &Path,
    mode: CacheMode,
) -> Result<ReprobuildBackend, ProtocolError> {
    let invalid = |message: String| {
        ProtocolError::new(
            ah_cache_algebra::protocol::ErrorCode::InvalidRequest,
            message,
        )
    };
    let store = std::path::absolute(store)
        .map_err(|e| invalid(format!("the store {}: {e}", store.display())))?;
    let repro_store_root = match &config.repro_store_root {
        Some(root) => std::path::absolute(root)
            .map_err(|e| invalid(format!("the repro store root {}: {e}", root.display())))?,
        None => store.join("repro-store"),
    };
    let repro = ReproCli::new(&config.repro, &repro_store_root)
        .map_err(invalid)?
        .with_tool_provisioning(config.tool_provisioning.clone());
    let action_cache = store.join("action-cache");
    let builder = Box::new(ReproBuilder::new(
        repro.clone(),
        store.join("work"),
        action_cache.clone(),
    ));
    let backend = match mode {
        CacheMode::Composable => StoreBackend::composable(&store, builder),
        CacheMode::WholeWorkspace => StoreBackend::whole_workspace(&store, builder),
    }?;
    Ok(ReprobuildBackend::new(
        backend.with_name(NAME),
        repro,
        store,
        action_cache,
        config.tool_provisioning.clone(),
        config.delivery.clone(),
    ))
}

/// The Reprobuild backend as a registrable factory: a definition that
/// declares `cache.backend = "reprobuild"` is prepared with it
/// ([`register`]).
#[derive(Clone, Debug)]
pub struct ReprobuildBackendFactory {
    config: BackendConfig,
}

impl ReprobuildBackendFactory {
    /// A factory of backends configured by `config`.
    pub fn new(config: BackendConfig) -> Self {
        Self { config }
    }
}

impl ah_cache_algebra::registry::BackendFactory for ReprobuildBackendFactory {
    fn id(&self) -> &str {
        NAME
    }

    fn open(
        &self,
        store: &Path,
        mode: CacheMode,
    ) -> Result<Box<dyn ah_cache_algebra::CacheBackend>, ProtocolError> {
        Ok(Box::new(open(&self.config, store, mode)?))
    }
}

/// Register the Reprobuild backend in `registry`, as the program that
/// composes Agent Harbor with Reprobuild does. A program that does not call
/// this runs every starting point on the shipped backends.
pub fn register(
    registry: &mut ah_cache_algebra::registry::BackendRegistry,
    config: BackendConfig,
) -> Result<(), ProtocolError> {
    registry.register(Box::new(ReprobuildBackendFactory::new(config)))
}
