// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session prompt assembly shared by every launch path
//! (`specs/Enabled-Practices.md` § "Prompt assembly", milestone EP2).
//!
//! The CLI launchers (`ah agent start --role`, `ah <agent>`, `ah session new`)
//! and the REST server's spawn paths (task sessions, SDK and workflow
//! sub-sessions, reviewers) call [`assemble`] with the session's role, agent,
//! merged configuration and the role's resolved Extension set. The result is a
//! [`PromptSnapshot`] the session records and reuses on resume and fork.
//!
//! The crate takes no task input for the system text. Delegated Agent Layer
//! sessions do not use it: their locked template stays as it is.

pub mod assembly;
pub mod base;
pub mod extensions;
pub mod includes;
pub mod origins;
pub mod role;
pub mod snapshot;
pub mod virtual_files;

pub use assembly::{AssemblyRequest, assemble};
pub use extensions::{AssemblyExtension, load_extensions, option_overrides, role_extension_set};
pub use snapshot::{
    ExtensionVersion, PromptSnapshot, RoleSelection, SnapshotExtension, sha256_hex,
};
pub use virtual_files::resolve_virtual_fragments;
