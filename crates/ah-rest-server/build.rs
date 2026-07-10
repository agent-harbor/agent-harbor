#![allow(clippy::disallowed_methods)]
// Build scripts must emit Cargo directives via println!
// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-rest-server.
//!
//! Git/version metadata is intentionally NOT embedded here (see
//! `crates/ah-cli/build.rs` for the rationale). This script only tracks the
//! embedded webui bundle and gates the AgentFS FUSE cfg. The health handler
//! reads any `GIT_SHA` / … values via `option_env!`, so a release/CI build can
//! still inject them as plain environment variables.

fn main() {
    // Re-run if the embedded webui bundle changes. `rust_embed` (see
    // `src/webui_assets.rs`, `#[folder = "../../webui/app/dist/client/"]`)
    // embeds these files at compile time, but Cargo does not otherwise track
    // them, so without this directive an incremental build can re-link `ah`
    // against a stale (or empty) webui embed after the CSR bundle is rebuilt.
    // The directory may be absent (`#[allow_missing = true]`); watching a
    // not-yet-existent path is fine — Cargo re-runs the build script once it
    // appears. Watch the directory and its Vite manifest so any rebuild shows.
    println!("cargo:rerun-if-changed=../../webui/app/dist/client");
    println!("cargo:rerun-if-changed=../../webui/app/dist/client/.vite/manifest.json");
    // Escape hatch for CI/release tooling to force a re-embed (e.g. right after
    // `build-webui-csr-embed`) without having to touch tracked source.
    println!("cargo:rerun-if-env-changed=AH_WEBUI_EMBED_REBUILD");

    // AgentFS import-mount FUSE gate.
    //
    // The `fuser` crate's build script links macFUSE UNCONDITIONALLY on macOS
    // (pkg-config `-lfuse`), so any macOS build that compiles `fuser` produces a
    // hard `LC_LOAD_DYLIB /usr/local/lib/libfuse.2.dylib`. In the shipped,
    // hardened-runtime app that dylib is absent on most machines and, when
    // present, is rejected by Library Validation (different Team ID). So on macOS
    // `fuser` is an OPT-IN dependency behind the `agentfs-import-fuse` feature and
    // the shipped build omits it, falling back to static materialization. On Linux
    // `fuser` uses the pure-Rust mount path (no external dylib) and is always on.
    //
    // Expose a single `agentfs_fuse` cfg so the source gates all fuser-using code
    // in one consistent way instead of repeating the platform+feature predicate.
    println!("cargo:rustc-check-cfg=cfg(agentfs_fuse)");
    let target_os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let fuse_feature = std::env::var("CARGO_FEATURE_AGENTFS_IMPORT_FUSE").is_ok();
    if target_os == "linux" || (target_os == "macos" && fuse_feature) {
        println!("cargo:rustc-cfg=agentfs_fuse");
    }
}
