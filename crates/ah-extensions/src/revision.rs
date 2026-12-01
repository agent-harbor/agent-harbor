// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Derive the EX18 [`ExtensionRevision`] snapshot of one verified artifact.
//!
//! [`crate::update_policy`] compares two *complete* snapshots: a package
//! subject, a per-part subject for every capability-bearing part, and a
//! `payload_digest` covering everything that is not a part. That partition has
//! to be derived from the signed bytes exactly once, in one place, because the
//! installed side of the comparison is rebuilt from a persisted record
//! ([`crate::update::installed_revision`]) and the two must agree byte for byte
//! or every update would look like a change.
//!
//! # The partition
//!
//! - A **UI plugin** owns every captured file under its declared directory.
//! - An **Active Proxy plugin** owns its nested manifest plus every entrypoint,
//!   resource and compatibility fixture that manifest declares — the same set
//!   the payload capture already captured and digest-checked when it verified the
//!   artifact.
//! - **Credentials, MCP servers and agent-native plugins** carry no payload
//!   bytes of their own; their content is their typed declaration.
//! - The **package payload** is everything left: the remaining captured files
//!   plus the manifest's package-level metadata with the per-part tables and the
//!   version string removed, since those belong to the parts and to the release
//!   bookkeeping respectively.
//!
//! The partition is verified, not assumed: a file claimed by two parts, or a
//! declared path that was never captured, is an error rather than a silently
//! dropped or double-counted input.
//!
//! Nothing here verifies a signature, approves a request, or installs anything.
//! It turns already-verified captured bytes into a comparable snapshot.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail};
use serde::Serialize;

use crate::capability::{CapabilityEnvelope, CapabilitySubject, PartType};
use crate::part_requests::derive_part_requests;
use crate::schema::{Extension, VersionIdentity};
use crate::update_policy::{ExtensionRevision, PartKey, PartRevision};

/// Domain tags. Every hashed field is length-prefixed under one of these so no
/// two different inputs can produce the same byte stream.
const PART_DOMAIN: &[u8] = b"ah.extra.part-content.v1";
const PAYLOAD_DOMAIN: &[u8] = b"ah.extra.package-payload.v1";

/// The reserved package subject every [`ExtensionRevision`] is rooted at.
pub(crate) fn package_subject(
    extra: &str,
    account: &str,
    publisher_key: &str,
) -> Result<CapabilitySubject> {
    Ok(CapabilitySubject::new(
        extra,
        PartType::Payload,
        "package",
        account,
        publisher_key,
    )?)
}

/// Build the complete snapshot of one verified artifact.
///
/// `account` must be the account the v2 signature authenticated; a legacy
/// advisory label is refused by the caller, because a snapshot is the identity
/// grants and update decisions are bound to.
pub(crate) fn derive(
    extra: &Extension,
    identity: &VersionIdentity,
    account: &str,
    publisher_key: &str,
    files: &BTreeMap<String, Vec<u8>>,
    executables: &BTreeSet<String>,
) -> Result<ExtensionRevision> {
    let declarations = declarations(extra)?;
    let attribution = attribution(extra, files)?;

    let mut claimed: BTreeMap<&str, PartKey> = BTreeMap::new();
    for (key, paths) in &attribution {
        for path in paths {
            if let Some(other) = claimed.insert(path.as_str(), key.clone()) {
                bail!(
                    "payload file '{path}' is claimed by two parts ({other:?} and {key:?}); the \
                     package partition must be unambiguous"
                );
            }
        }
    }

    let mut parts = Vec::new();
    for derived in derive_part_requests(extra)? {
        let key = PartKey {
            part_type: derived.part_type,
            part_id: derived.part_id.clone(),
        };
        let declaration = declarations.get(&key).ok_or_else(|| {
            anyhow::anyhow!("no typed declaration found for capability-bearing part {key:?}")
        })?;
        let subject = CapabilitySubject::new(
            &identity.name,
            key.part_type,
            &key.part_id,
            account,
            publisher_key,
        )?;
        let envelope = CapabilityEnvelope::new(subject, derived.requests)?;
        let content = part_digest(
            &key,
            declaration,
            attribution.get(&key).unwrap_or(&BTreeSet::new()),
            files,
            executables,
        )?;
        parts.push(PartRevision::new(envelope, &content)?);
    }

    let payload = payload_digest(extra, &claimed, files, executables)?;
    Ok(ExtensionRevision::new(
        package_subject(&identity.name, account, publisher_key)?,
        &identity.version,
        &identity.content_hash,
        &payload,
        parts,
    )?)
}

/// The typed declaration behind every capability-bearing part, keyed the same
/// way [`derive_part_requests`] keys its output.
fn declarations(extra: &Extension) -> Result<BTreeMap<PartKey, serde_json::Value>> {
    let manifest = &extra.manifest;
    let mut map = BTreeMap::new();
    let mut insert =
        |part_type: PartType, id: &str, value: Result<serde_json::Value>| -> Result<()> {
            let key = PartKey {
                part_type,
                part_id: id.to_string(),
            };
            if map.insert(key.clone(), value?).is_some() {
                bail!("duplicate typed declaration for part {key:?}");
            }
            Ok(())
        };
    for credential in &manifest.credentials {
        insert(
            PartType::Credential,
            &credential.name,
            canonical(credential),
        )?;
    }
    for server in &manifest.mcp_servers {
        insert(PartType::McpServer, &server.name, canonical(server))?;
    }
    for plugin in &manifest.plugins {
        insert(PartType::AgentNative, &plugin.name, canonical(plugin))?;
    }
    for ui in &manifest.ui_plugins {
        insert(PartType::UiPlugin, &ui.path, canonical(ui))?;
    }
    for part in extra.active_proxy_inspection() {
        // The nested manifest is what the Active Proxy part actually declares;
        // the outer table entry is just the pointer to it.
        insert(
            PartType::ActiveProxy,
            &part.id,
            canonical(&(&part.manifest_path, &part.manifest)),
        )?;
    }
    Ok(map)
}

/// Which captured payload files belong to which part.
fn attribution(
    extra: &Extension,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<BTreeMap<PartKey, BTreeSet<String>>> {
    let mut map: BTreeMap<PartKey, BTreeSet<String>> = BTreeMap::new();
    for ui in &extra.manifest.ui_plugins {
        let prefix = format!("{}/", ui.path);
        let owned: BTreeSet<String> = files
            .keys()
            .filter(|path| path.as_str() == ui.path || path.starts_with(&prefix))
            .cloned()
            .collect();
        if owned.is_empty() {
            bail!(
                "UI plugin '{}' declares a directory with no captured files",
                ui.path
            );
        }
        map.insert(
            PartKey {
                part_type: PartType::UiPlugin,
                part_id: ui.path.clone(),
            },
            owned,
        );
    }
    for part in extra.active_proxy_inspection() {
        let mut owned = BTreeSet::from([part.manifest_path.clone()]);
        owned.extend(part.manifest.entrypoints.iter().map(|e| e.path.clone()));
        owned.extend(part.manifest.resources.iter().map(|r| r.path.clone()));
        owned.extend(
            part.manifest
                .rules
                .iter()
                .flat_map(|rule| &rule.compatibility_fixtures)
                .map(|fixture| fixture.path.clone()),
        );
        for path in &owned {
            if !files.contains_key(path) {
                bail!(
                    "Active Proxy part '{}' declares '{path}', which is not a captured payload \
                     file",
                    part.id
                );
            }
        }
        map.insert(
            PartKey {
                part_type: PartType::ActiveProxy,
                part_id: part.id.clone(),
            },
            owned,
        );
    }
    Ok(map)
}

/// One part's content digest: its typed identity, its declaration, and every
/// byte it owns.
fn part_digest(
    key: &PartKey,
    declaration: &serde_json::Value,
    owned: &BTreeSet<String>,
    files: &BTreeMap<String, Vec<u8>>,
    executables: &BTreeSet<String>,
) -> Result<String> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(PART_DOMAIN);
    field(
        &mut hasher,
        b"part-type",
        part_type_token(key.part_type)?.as_bytes(),
    );
    field(&mut hasher, b"part-id", key.part_id.as_bytes());
    field(
        &mut hasher,
        b"declaration",
        serde_json::to_vec(declaration)
            .context("serialize part declaration")?
            .as_slice(),
    );
    hash_files(&mut hasher, owned, files, executables)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// The package payload digest: package-level metadata plus every captured file
/// no part claimed.
fn payload_digest(
    extra: &Extension,
    claimed: &BTreeMap<&str, PartKey>,
    files: &BTreeMap<String, Vec<u8>>,
    executables: &BTreeSet<String>,
) -> Result<String> {
    // Package metadata WITHOUT the per-part tables (they are digested by their
    // own parts) and without the version string (release bookkeeping, already
    // carried by `ExtensionRevision::version`). Everything else — description,
    // title, readme reference, options, requires, pricing — is package content
    // and a change to it is a real package change.
    let mut metadata = extra.manifest.clone();
    metadata.version = String::new();
    metadata.credentials.clear();
    metadata.mcp_servers.clear();
    metadata.plugins.clear();
    metadata.ui_plugins.clear();
    metadata.active_proxy_plugins.clear();

    let mut hasher = blake3::Hasher::new();
    hasher.update(PAYLOAD_DOMAIN);
    field(
        &mut hasher,
        b"metadata",
        serde_json::to_vec(&metadata).context("serialize package metadata")?.as_slice(),
    );
    let unclaimed: BTreeSet<String> = files
        .keys()
        .filter(|path| !claimed.contains_key(path.as_str()))
        .cloned()
        .collect();
    hash_files(&mut hasher, &unclaimed, files, executables)?;
    Ok(hasher.finalize().to_hex().to_string())
}

/// Absorb a sorted set of captured files: path, execution intent, and content.
fn hash_files(
    hasher: &mut blake3::Hasher,
    paths: &BTreeSet<String>,
    files: &BTreeMap<String, Vec<u8>>,
    executables: &BTreeSet<String>,
) -> Result<()> {
    field(hasher, b"file-count", &(paths.len() as u64).to_le_bytes());
    for path in paths {
        let bytes = files
            .get(path)
            .ok_or_else(|| anyhow::anyhow!("declared payload file '{path}' was not captured"))?;
        field(hasher, b"path", path.as_bytes());
        field(
            hasher,
            b"executable",
            &[u8::from(executables.contains(path))],
        );
        field(hasher, b"content", blake3::hash(bytes).as_bytes());
    }
    Ok(())
}

/// Length-prefixed, tagged field. Prefixing is what makes concatenation
/// injective: without it, adjacent fields could be re-split.
fn field(hasher: &mut blake3::Hasher, tag: &[u8], bytes: &[u8]) {
    hasher.update(&(tag.len() as u64).to_le_bytes());
    hasher.update(tag);
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
}

/// The closed registry's own serialized token for a part type, so the digest
/// follows the registry rather than a second hand-written spelling.
fn part_type_token(part_type: PartType) -> Result<String> {
    serde_json::to_value(part_type)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .ok_or_else(|| anyhow::anyhow!("part type {part_type:?} has no canonical token"))
}

fn canonical<T: Serialize>(value: &T) -> Result<serde_json::Value> {
    serde_json::to_value(value).context("canonicalize typed declaration")
}
