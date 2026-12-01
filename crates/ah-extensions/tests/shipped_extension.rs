// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! D8 verification: the FIRST-CLASS `figma-wireframing` Extension that `ah` ships
//! in its standard library (`ah-lib/extensions/figma-wireframing/`) is a genuine,
//! valid Extension — it parses and validates through the REAL `load_extension`
//! add-from-file primitive with its real manifest AND its real skill payload.
//!
//! This is the motivating worked example of the Extensions initiative: the Figma
//! wireframing setup (official Figma MCP + a `figma-pat` credential + the
//! `figma-wireframing` skill) that once had to be hand-wired into `.mcp.json`
//! now collapses into ONE shipped Extension declaration. The CLI `ah extensions add
//! --from` half of the proof lives in `crates/ah-cli/tests`.

use std::path::PathBuf;

use ah_domain_types::McpTransportType;
use ah_extensions::{CredentialKind, Extension, InjectTarget, load_extension};

/// Absolute path to the shipped Extension directory under `ah-lib/`.
fn shipped_extension_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../ah-lib/extensions/figma-wireframing")
        .canonicalize()
        .expect("shipped figma-wireframing Extension directory exists under ah-lib/")
}

/// The shipped `figma-wireframing` Extension loads through the real add-from-file
/// primitive: its manifest declares the official Figma HTTP MCP, a `figma-pat`
/// `bearer_token` credential injected as `env FIGMA_API_KEY`, and the
/// `figma-wireframing` skill — and its skill payload is actually present and
/// folded into the content address.
#[test]
fn verify_shipped_figma_wireframing_extra_loads() {
    let dir = shipped_extension_dir();

    // Load through the REAL add-from-file primitive (manifest + payload); a
    // missing/unreadable skill payload would fail here.
    let extra = load_extension(&dir).expect("load_extension reads the shipped Extension directory");
    let manifest = &extra.manifest;

    // Identity.
    assert_eq!(manifest.name, "figma-wireframing");
    assert_eq!(manifest.version, "1.0.0");
    assert_eq!(
        manifest.description,
        "Wireframe websites in Figma from a Website-IA."
    );

    // Skill payload reference + the payload file really exists on disk.
    assert_eq!(manifest.skills.len(), 1);
    assert_eq!(manifest.skills[0].path, "skills/figma-wireframing.md");
    assert!(
        dir.join(&manifest.skills[0].path).is_file(),
        "the shipped Extension's skill payload must exist"
    );

    // MCP server: the official Figma remote Dev-Mode HTTP server.
    assert_eq!(manifest.mcp_servers.len(), 1);
    let figma = &manifest.mcp_servers[0];
    assert_eq!(figma.name, "figma");
    assert_eq!(figma.transport_type, McpTransportType::Http);
    assert_eq!(figma.url.as_deref(), Some("https://mcp.figma.com/mcp"));
    assert!(figma.command.is_none());

    // Credential: figma-pat bearer_token injected as env FIGMA_API_KEY — the
    // vault-backed replacement for the plaintext `.mcp.json` env field.
    assert_eq!(manifest.credentials.len(), 1);
    let cred = &manifest.credentials[0];
    assert_eq!(cred.name, "figma-pat");
    assert_eq!(cred.kind, CredentialKind::BearerToken);
    assert_eq!(cred.scopes, vec!["file_content:read".to_string()]);
    assert_eq!(
        cred.inject_as,
        InjectTarget::Env("FIGMA_API_KEY".to_string())
    );

    // [requires] facets.
    assert!(manifest.requires.mcp);
    assert!(manifest.requires.skills);

    // The shipped Extension is PRIVILEGED (it grants MCP + secret access) — the
    // trust surface EX7's confirm-before-install gate keys on.
    assert!(
        extra.is_privileged(),
        "an Extension with an MCP server + credential is privileged"
    );

    // The payload is folded into the content address: loading the directory
    // (manifest + real skill file) differs from hashing the manifest alone,
    // proving the skill payload was actually read from disk.
    let raw_manifest =
        std::fs::read_to_string(dir.join("extra.toml")).expect("read the shipped extra.toml");
    let manifest_only =
        Extension::from_str(&raw_manifest).expect("re-parse the shipped manifest alone");
    assert_ne!(
        extra.content_address(),
        manifest_only.content_address(),
        "load_extension must fold the skill payload into the content address"
    );
    assert_eq!(extra.content_address().len(), 64);
}
