// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The Rust form of the backend contract.

use crate::protocol::{
    Artifact, BackendDescription, BundleManifest, CombineParams, Compatibility, CompatibleParams,
    ContractOutcome, ContractParams, ErrorCode, ExportParams, ExportResult, ImportParams,
    ImportResult, InspectParams, ProduceParams, ProtocolError,
};

/// A cache backend (`specs/Named-Starting-Points.md` § "Cache algebra").
///
/// One method per protocol operation; each takes the operation's wire
/// parameters and returns its wire result, so an in-process implementation
/// and a backend process ([`crate::client::WireBackend`]) are interchangeable
/// and are held to the same laws by [`crate::conformance`]. Agent Harbor reads
/// identities, members, content digests, parents and explanations, and never
/// the artifacts' contents.
pub trait CacheBackend {
    /// `describe`: name, version, protocol and schema versions, mode.
    fn describe(&self) -> Result<BackendDescription, ProtocolError>;
    /// `produce`: build an artifact for a selection.
    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError>;
    /// `combine`: one artifact for the union of the inputs' selections.
    /// A whole-workspace backend refuses it with `not-composable`.
    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError>;
    /// `compatible`: whether two artifacts may be combined or substituted.
    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError>;
    /// `contract`: the artifact without what derives from the excluded
    /// repositories, or "rebuild".
    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError>;
    /// `export`: write a bundle holding exactly the requested artifacts.
    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError>;
    /// `import`: verify a bundle and make its artifacts available.
    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError>;
    /// `inspect` (schema revision 3): verify a bundle against its digest and
    /// the backend's own validity check and read its manifest, writing
    /// nothing a backend or a target keeps. A backend of an earlier revision
    /// answers `unknown-operation`, which this default does.
    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        let _ = params;
        Err(ProtocolError::new(
            ErrorCode::UnknownOperation,
            "this backend does not implement inspect (cache backend schema revision 3)",
        ))
    }
}

impl<T: CacheBackend + ?Sized> CacheBackend for Box<T> {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        (**self).describe()
    }
    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        (**self).produce(params)
    }
    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        (**self).combine(params)
    }
    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        (**self).compatible(params)
    }
    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        (**self).contract(params)
    }
    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        (**self).export(params)
    }
    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        (**self).import(params)
    }
    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        (**self).inspect(params)
    }
}
