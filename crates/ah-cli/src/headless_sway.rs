// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Shared headless-sway configuration for production desktop sessions.

use anyhow::{Context, Result};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

/// The managed desktop configuration is compiled into `ah` so installed
/// binaries and builds in an external `CARGO_TARGET_DIR` do not depend on a
/// repository checkout at runtime.
pub(crate) const HEADLESS_SWAY_CONFIG: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../nix/sway-headless.conf"
));

/// An owner-only copy of [`HEADLESS_SWAY_CONFIG`] held for a compositor's
/// lifetime and removed automatically when its owner is dropped.
pub(crate) struct MaterializedSwayConfig {
    file: tempfile::NamedTempFile,
}

impl MaterializedSwayConfig {
    pub(crate) fn path(&self) -> &Path {
        self.file.path()
    }
}

/// Materialize the bundled config in a session runtime using atomic exclusive
/// creation. A random suffix permits concurrent compositors in a shared
/// `XDG_RUNTIME_DIR`; the returned guard removes the file during teardown.
pub(crate) fn materialize_sway_config(runtime_dir: &Path) -> Result<MaterializedSwayConfig> {
    let mut file = tempfile::Builder::new()
        .prefix(".ah-sway-headless-")
        .suffix(".conf")
        .permissions(std::fs::Permissions::from_mode(0o600))
        .tempfile_in(runtime_dir)
        .with_context(|| {
            format!(
                "create managed sway config in runtime {}",
                runtime_dir.display()
            )
        })?;
    file.write_all(HEADLESS_SWAY_CONFIG.as_bytes())
        .with_context(|| format!("write managed sway config at {}", file.path().display()))?;
    file.flush()
        .with_context(|| format!("flush managed sway config at {}", file.path().display()))?;
    Ok(MaterializedSwayConfig { file })
}
