// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Build script for ah-domain-types: compiles the build channel and the
//! checkout id into every binary
//! ([Local-State-Channels.md § Build channels](../../specs/Local-State-Channels.md#build-channels)).
//!
//! `AH_BUILD_CHANNEL` is `release` or `dev`; unset means `dev`, and any other
//! value fails the build. A `dev` build's checkout id is derived from
//! `AH_BUILD_CHECKOUT_REVISION` when a Nix derivation sets it, else from the
//! canonical path of the Cargo workspace root. `AH_BUILD_SOURCE_REVISION`,
//! when a Nix derivation sets it, is the commit the `ah_build_info` version
//! names. The rules live in
//! `src/build_channel/inputs.rs`, which the library compiles and tests too.
//!
//! The script reads no git state, so a commit or checkout does not rerun it;
//! it reruns only when one of its inputs changes.

// Build scripts talk to Cargo through stdout and report failures on stderr.
#![allow(clippy::disallowed_methods)]

#[path = "src/build_channel/inputs.rs"]
mod inputs;

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/build_channel/inputs.rs");
    println!("cargo:rerun-if-env-changed={}", inputs::CHANNEL_VARIABLE);
    println!(
        "cargo:rerun-if-env-changed={}",
        inputs::CHECKOUT_REVISION_VARIABLE
    );
    println!(
        "cargo:rerun-if-env-changed={}",
        inputs::SOURCE_REVISION_VARIABLE
    );

    let Some(manifest_dir) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        eprintln!("error: CARGO_MANIFEST_DIR is not set; run this build script through Cargo");
        std::process::exit(1);
    };
    let resolved = inputs::resolve(
        std::env::var_os(inputs::CHANNEL_VARIABLE).as_deref(),
        std::env::var_os(inputs::CHECKOUT_REVISION_VARIABLE).as_deref(),
        &PathBuf::from(manifest_dir),
    );
    let source_revision = inputs::parse_source_revision(
        std::env::var_os(inputs::SOURCE_REVISION_VARIABLE).as_deref(),
    );
    match resolved.and_then(|resolved| Ok((resolved, source_revision?))) {
        Ok((resolved, source_revision)) => {
            println!(
                "cargo:rustc-env={}={}",
                inputs::RESOLVED_CHANNEL_VARIABLE,
                resolved.channel.as_str()
            );
            println!(
                "cargo:rustc-env={}={}",
                inputs::RESOLVED_CHECKOUT_ID_VARIABLE,
                resolved.checkout_id.as_deref().unwrap_or("")
            );
            println!(
                "cargo:rustc-env={}={}",
                inputs::RESOLVED_SOURCE_REVISION_VARIABLE,
                source_revision.as_deref().unwrap_or("")
            );
        }
        Err(error) => {
            // Cargo prints a failed build script's stderr; the message names
            // the variable and the refused value.
            eprintln!("error: {error}");
            std::process::exit(1);
        }
    }
}
