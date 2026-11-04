// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! What the plugin-host tests share: where they find the host's runner.
//!
//! Those tests run the REAL `js-libs/plugin-host/src/serve.ts` host under the
//! repository's own `tsx`, which `yarn install` puts in `node_modules/.bin`
//! (`.yarnrc.yml` sets `nodeLinker: node-modules`). In a checkout whose
//! JavaScript dependencies are not installed the supervisor cannot start the
//! host, and a test that waits for it would only report that no child ever
//! ran. Every test resolves the runner here first, so a missing runner fails
//! the test naming the file and the command that installs it.

use std::path::{Path, PathBuf};

/// Where the repository's `tsx` is (`<repo>/node_modules/.bin/tsx`), whether
/// or not it is installed: for a test that configures the host but checks
/// that none is started.
pub fn repo_tsx_path() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .expect("repo root is two levels above the crate manifest")
        .join("node_modules/.bin/tsx")
}

/// The repository's `tsx` ([`repo_tsx_path`]), for a test that starts the
/// host.
///
/// # Panics
///
/// When it does not resolve to a file (the JavaScript dependencies are not
/// installed): the message names the path and `yarn install`.
pub fn repo_tsx_bin() -> PathBuf {
    let tsx = repo_tsx_path();
    assert!(
        tsx.is_file(),
        "the plugin host runs under the repository's tsx ({}), which is missing: \
         install the JavaScript dependencies (`yarn install`)",
        tsx.display()
    );
    tsx
}
