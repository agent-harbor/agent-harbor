// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The capabilities a materializer may need from the preparer.
//!
//! A plan lists the capabilities its materialization needs; a descriptor lists
//! the ones its materializer may ever need. The preparer refuses a plan that
//! needs a capability it does not grant, before anything is written
//! (`specs/Workspace-Repositories.md` §"Project materializer protocol":
//! "Reject … unsupported capabilities"). The vocabulary is closed: a name
//! outside it is unsupported, never ignored.

use std::collections::BTreeSet;

/// Fetch from repository remotes during `resolve` and `materialize`.
pub const NETWORK_FETCH: &str = "network.fetch";
/// Use scoped repository credentials (references, never secrets).
pub const CREDENTIALS_REPOSITORY: &str = "credentials.repository";
/// Initialize Git submodules of materialized repositories.
pub const GIT_SUBMODULES: &str = "git.submodules";
/// Run build steps of the workspace. Build hooks need the same explicit
/// authorization as other executable workspace assets, which no preparer
/// grants yet, so a plan needing it is refused.
pub const BUILD_HOOKS: &str = "build-hooks";

/// Every capability name of protocol version 1.
pub const VOCABULARY: &[&str] = &[
    NETWORK_FETCH,
    CREDENTIALS_REPOSITORY,
    GIT_SUBMODULES,
    BUILD_HOOKS,
];

/// What a preparer grants by default: everything but build hooks.
pub fn default_granted() -> BTreeSet<String> {
    [NETWORK_FETCH, CREDENTIALS_REPOSITORY, GIT_SUBMODULES]
        .into_iter()
        .map(str::to_string)
        .collect()
}

/// Whether `name` is in the vocabulary.
pub fn is_known(name: &str) -> bool {
    VOCABULARY.contains(&name)
}
