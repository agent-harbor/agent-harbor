// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Remote-executor Extension delivery (EX4 / D6 of the Extensions initiative).
//!
//! The LOCAL launch path ([`crate::agent::extensions_launch`]) materializes the
//! effective Extension set's per-agent artifacts directly onto the executor the
//! agent runs on, at the `AgentStartArgs::run` seam. For a **remote** executor
//! (devcontainer / VM / cloud) the agent runs elsewhere, so the same translated
//! artifacts must be **delivered** into the remote executor and materialized
//! where the remote agent reads them (its HOME).
//!
//! This module reuses the **same** EX2 translator + EX7 confinement + EX2
//! materialize the local seam uses — it does NOT reimplement translation — to
//! produce a portable, non-secret *delivery bundle* (a gzip'd tar of the
//! agent-native skill / MCP artifacts). The bundle then rides into the executor
//! as a base64 env value ([`EXTRAS_BUNDLE_ENV`]): the devcontainer / VM launcher
//! relays it through `runtime_env` → `docker run --env`, and the in-container
//! bootstrap (or, for hosted cloud-agent providers, the `<agent>-setup` shell
//! seam via `common-materialize-extensions`) unpacks it into the agent HOME.
//!
//! **Credentials are NOT in the bundle.** The secret material rides the existing
//! cross-executor vault sync; only the non-secret skill / MCP payload travels
//! here — which is exactly what [`extensions_translate::materialize`] writes (it
//! never writes secrets; those are injected separately by the local injector /
//! the vault sync).
//!
//! **Fail-closed.** A translation or confinement (EX7) failure aborts BEFORE any
//! bundle is produced, mirroring the local seam — a remote launch never delivers
//! an Extension that exceeds its declared capabilities.
//!
//! See `specs/Extensions.md` §"Executors" and the `EX4` milestone in
//! `milestones/Extensions.milestones.org` (the remote-executor delivery task).

use std::collections::BTreeMap;
use std::io::Read as _;
use std::path::{Component, Path, PathBuf};

use ah_agents::extensions_translate;
use ah_domain_types::AgentSoftware;
use anyhow::{Context, Result, bail};
use base64::Engine as _;

use crate::agent::extensions_launch::{ResolvedExtension, confine_to_declared_capabilities};

/// The env var carrying the base64 gzip-tar delivery bundle into a remote
/// executor. The devcontainer / VM launcher relays it via `runtime_env`
/// (`docker run --env <NAME>=<b64>`); the in-container agent-launch hook
/// ([`crate::server`]) and the hosted-provider `common-materialize-extensions` shell
/// step both read it and materialize the bundle into the agent HOME.
pub const EXTRAS_BUNDLE_ENV: &str = "AH_EXTRAS_BUNDLE_BASE64";

/// One file carried in a delivery bundle: a repo-/home-relative path plus its
/// bytes. Produced by unpacking the gzip tar; consumed either by writing under a
/// remote root ([`materialize_bundle_into`]) or via the in-container
/// privilege-aware credential-file writer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BundledFile {
    /// The path relative to the agent HOME the file materializes under (e.g.
    /// `.claude/skills/<name>/SKILL.md`, `.mcp.json`, `.codex/config.toml`).
    pub relative_path: String,
    /// The file's bytes.
    pub contents: Vec<u8>,
}

/// Build the remote-delivery bundle for the resolved effective Extension set,
/// targeting `(agent, version)`.
///
/// Reuses the SAME translate → confine → materialize path as the local seam
/// (via [`extensions_translate`] + [`confine_to_declared_capabilities`]),
/// materializing into a throwaway staging dir and packaging the resulting
/// agent-native tree as a gzip'd tar.
///
/// Returns `Ok(None)` when the effective set materializes no artifacts for this
/// agent (e.g. a skills-only set for an agent that cannot host skills — the
/// unsupported diagnostics are surfaced by the translator, nothing to deliver).
/// Returns `Ok(Some(bytes))` with the raw gzip-tar bundle otherwise (see
/// [`encode_bundle`] for the env value). **Fails closed** on a translation /
/// confinement error — nothing is delivered.
///
/// This is the no-option-override convenience: it resolves every Extension's
/// `${options.<key>}` from the manifest's declared defaults only. The LIVE remote
/// launch uses [`build_remote_extras_bundle_with_options`] to thread the SAME
/// per-task option map the local seam builds (EX12/EX13), so a stored/per-task
/// option value reaches the delivered artifacts.
pub fn build_remote_extras_bundle(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
) -> Result<Option<Vec<u8>>> {
    build_remote_extras_bundle_with_options(resolved, agent, version, &BTreeMap::new())
}

/// Like [`build_remote_extras_bundle`], but threads the per-Extension **option
/// override map** (`extra name → { key → value }`, EX12/EX13) into the translator
/// so a stored/per-task option value reaches the delivered skill / MCP artifact
/// via `${options.<key>}` interpolation — the remote-delivery mirror of the local
/// seam's [`crate::agent::extensions_launch::materialize_and_apply_with_options`].
///
/// The overrides are the resolved per-task option map the local path builds via
/// [`crate::agent::extensions_launch::build_launch_option_overrides`] (stored
/// per-scope `extensions.<name>.options.<key>` values with the per-task `--with
/// name:key=value` overrides layered on top, per-task winning), so the remote
/// executor materializes exactly the same interpolated artifacts the local
/// executor would.
pub fn build_remote_extras_bundle_with_options(
    resolved: &[ResolvedExtension],
    agent: AgentSoftware,
    version: &str,
    option_overrides: &BTreeMap<String, BTreeMap<String, String>>,
) -> Result<Option<Vec<u8>>> {
    if resolved.is_empty() {
        return Ok(None);
    }

    let sources: Vec<extensions_translate::ExtensionPayload<'_>> = resolved
        .iter()
        .map(|item| extensions_translate::ExtensionPayload::new(&item.extra, &item.dir))
        .collect();

    let outcome =
        extensions_translate::translate_with_options(&sources, agent, version, option_overrides)
            .with_context(|| {
                format!(
                    "translating {} Extension(s) for remote delivery to {agent:?}",
                    resolved.len()
                )
            })?;

    // EX7 confinement — the identical guard the local seam runs, BEFORE any
    // write, so a confinement violation delivers nothing.
    confine_to_declared_capabilities(resolved, &outcome)?;

    let staging =
        tempfile::tempdir().context("creating Extensions staging dir for remote delivery")?;
    let artifacts = extensions_translate::materialize(&outcome, staging.path())
        .context("materializing Extensions for remote delivery")?;
    if artifacts.is_empty() {
        // Nothing hostable for this agent; deliver nothing.
        return Ok(None);
    }

    let bundle = pack_dir_to_gzip_tar(staging.path())
        .context("packing materialized Extensions into a delivery bundle")?;
    Ok(Some(bundle))
}

/// Base64-encode a gzip-tar bundle into the [`EXTRAS_BUNDLE_ENV`] env value.
pub fn encode_bundle(gzip_tar: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(gzip_tar)
}

/// Decode an [`EXTRAS_BUNDLE_ENV`] env value back into the gzip-tar bytes.
/// Fails closed on a malformed value.
pub fn decode_bundle(env_value: &str) -> Result<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(env_value.trim())
        .context("decoding the Extensions delivery bundle (fail-closed)")
}

/// Unpack a gzip-tar bundle into a flat list of home-relative files, guarding
/// against path traversal. Shared by [`materialize_bundle_into`] and the
/// in-container privilege-aware writer, so there is one unpack definition.
pub fn read_bundle_entries(gzip_tar: &[u8]) -> Result<Vec<BundledFile>> {
    let decoder = flate2::read::GzDecoder::new(gzip_tar);
    let mut archive = tar::Archive::new(decoder);
    let mut files = Vec::new();
    for entry in archive.entries().context("reading the Extensions delivery tar")? {
        let mut entry = entry.context("reading a delivery tar entry")?;
        if !entry.header().entry_type().is_file() {
            continue;
        }
        let path = entry.path().context("reading a delivery tar entry path")?.into_owned();
        let relative = normalize_bundle_path(&path)?;
        let mut contents = Vec::new();
        entry.read_to_end(&mut contents).context("reading delivery tar entry bytes")?;
        files.push(BundledFile {
            relative_path: relative,
            contents,
        });
    }
    Ok(files)
}

/// Decode an [`EXTRAS_BUNDLE_ENV`] env value straight to its home-relative
/// files. Convenience for the in-container consumer.
pub fn decode_bundle_files(env_value: &str) -> Result<Vec<BundledFile>> {
    let gzip_tar = decode_bundle(env_value)?;
    read_bundle_entries(&gzip_tar)
}

/// Materialize a gzip-tar bundle into `dest_root` (the remote agent's HOME),
/// returning the absolute paths written. Reuses [`read_bundle_entries`] and
/// writes each file under `dest_root`, refusing any entry whose normalized path
/// would escape the root.
///
/// This is the direct (non-privilege-dropping) remote-materialize used by the
/// self-contained delivery test and any caller that owns `dest_root`. The
/// in-container hook that must write as the agent user routes each
/// [`read_bundle_entries`] file through the existing privilege-aware
/// credential-file writer instead.
pub fn materialize_bundle_into(gzip_tar: &[u8], dest_root: &Path) -> Result<Vec<PathBuf>> {
    let entries = read_bundle_entries(gzip_tar)?;
    let mut written = Vec::with_capacity(entries.len());
    for file in entries {
        let target = dest_root.join(&file.relative_path);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating remote Extension dir {}", parent.display()))?;
        }
        std::fs::write(&target, &file.contents)
            .with_context(|| format!("materializing remote Extension file {}", target.display()))?;
        written.push(target);
    }
    Ok(written)
}

/// Package a directory tree as a gzip'd tar with home-relative entries.
fn pack_dir_to_gzip_tar(root: &Path) -> Result<Vec<u8>> {
    use flate2::Compression;
    use flate2::write::GzEncoder;

    let encoder = GzEncoder::new(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    builder.follow_symlinks(false);
    // Entries are prefixed with `./` and stay relative to `root`, so unpacking
    // into the remote HOME reproduces the same agent-native layout there.
    builder
        .append_dir_all(".", root)
        .context("appending the staging tree to the tar")?;
    let encoder = builder.into_inner().context("finalizing the delivery tar")?;
    encoder.finish().context("finalizing the delivery gzip")
}

/// Normalize a tar entry path into a home-relative `String`, refusing an
/// absolute path, a `..` component, or a filesystem prefix so a malicious /
/// malformed bundle can never escape the remote HOME (fail-closed). A leading
/// `./` (as [`tar::Builder::append_dir_all`] with `.` emits) is stripped.
fn normalize_bundle_path(path: &Path) -> Result<String> {
    let mut parts: Vec<String> = Vec::new();
    for component in path.components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => bail!(
                "refusing to materialize: Extension delivery bundle entry '{}' must be a relative \
                 path under the agent HOME with no '..' or absolute components (fail-closed)",
                path.display()
            ),
        }
    }
    if parts.is_empty() {
        bail!(
            "refusing to materialize: Extension delivery bundle contains an empty entry path \
             (fail-closed)"
        );
    }
    Ok(parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ah_extensions::RevocationList;
    use config_core::Scope;
    use std::path::PathBuf;

    use crate::agent::extensions_launch::{ExtensionStore, resolve_launch_extras};

    /// An on-disk [`ExtensionStore`] backed by a temp dir (mirrors the launch-path
    /// tests): each named Extension is written to `<root>/<name>/extra.toml` (+
    /// payload) so `load_extension` reads a real directory.
    struct TempStore {
        root: PathBuf,
        names: std::collections::HashSet<String>,
    }

    impl TempStore {
        fn new(root: PathBuf) -> Self {
            Self {
                root,
                names: std::collections::HashSet::new(),
            }
        }

        fn add(&mut self, name: &str, manifest: &str) {
            let dir = self.root.join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("extra.toml"), manifest).unwrap();
            for line in manifest.lines() {
                if let Some(rest) = line.trim().strip_prefix("path = ") {
                    let rel = rest.trim().trim_matches('"');
                    let payload_path = dir.join(rel);
                    if let Some(parent) = payload_path.parent() {
                        std::fs::create_dir_all(parent).unwrap();
                    }
                    std::fs::write(
                        &payload_path,
                        format!("---\nname: {name}\ndescription: remote skill\n---\n# body\n"),
                    )
                    .unwrap();
                }
            }
            self.names.insert(name.to_string());
        }
    }

    impl ExtensionStore for TempStore {
        fn extra_dir(&self, name: &str) -> Option<PathBuf> {
            self.names.contains(name).then(|| self.root.join(name))
        }
    }

    fn skill_and_mcp_manifest(name: &str) -> String {
        format!(
            "name = \"{name}\"\nversion = \"1.0.0\"\ndescription = \"remote-delivery fixture\"\n\n\
             [[skills]]\npath = \"skills/{name}.md\"\n\n\
             [[mcp_servers]]\nname = \"{name}-mcp\"\ntype = \"http\"\nurl = \"https://example.test/mcp\"\n"
        )
    }

    fn v(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The remote-delivery bundle genuinely carries the resolved effective set's
    /// translated skill + MCP artifacts, and materializing it into a temp
    /// "remote" HOME reproduces exactly the agent-native layout the remote agent
    /// reads — reusing the same translator/materialize as the local seam. No
    /// mocks: a real store → real resolve → real translate/materialize → real
    /// gzip-tar → real unpack.
    #[test]
    #[serial_test::parallel(env)]
    fn test_remote_bundle_delivers_and_materializes_extra() {
        let temp = tempfile::TempDir::new().unwrap();
        let mut store = TempStore::new(temp.path().to_path_buf());
        store.add("acme", &skill_and_mcp_manifest("acme"));

        let per_scope = vec![(Scope::User, v(&["acme"]))];
        let resolved =
            resolve_launch_extras(&per_scope, &[], &[], &store, &RevocationList::empty()).unwrap();
        assert_eq!(resolved.len(), 1, "one effective Extension resolved");

        // Claude hosts both skills and MCP; the bundle should carry both.
        let caps = AgentSoftware::Claude.extra_translation_capability();
        let bundle =
            build_remote_extras_bundle(&resolved, AgentSoftware::Claude, caps.verified_version)
                .unwrap()
                .expect("skill+MCP Extension yields a non-empty delivery bundle");

        // Deliver: base64 round-trip through the env-value shape, then unpack
        // into a temp "remote" HOME.
        let env_value = encode_bundle(&bundle);
        let decoded = decode_bundle(&env_value).unwrap();
        assert_eq!(decoded, bundle, "env-value round-trip is lossless");

        let remote_home = tempfile::TempDir::new().unwrap();
        let written = materialize_bundle_into(&decoded, remote_home.path()).unwrap();
        assert!(
            !written.is_empty(),
            "materialize wrote artifacts into the remote HOME"
        );

        // The Claude-native skill + MCP artifacts land where the remote agent
        // reads them.
        let skill = remote_home.path().join(".claude/skills/acme/SKILL.md");
        let mcp = remote_home.path().join(".mcp.json");
        assert!(skill.is_file(), "skill materialized at {}", skill.display());
        assert!(
            mcp.is_file(),
            "MCP config materialized at {}",
            mcp.display()
        );

        let skill_body = std::fs::read_to_string(&skill).unwrap();
        assert!(
            skill_body.contains("remote skill"),
            "skill payload delivered: {skill_body}"
        );
        let mcp_body = std::fs::read_to_string(&mcp).unwrap();
        assert!(
            mcp_body.contains("acme-mcp"),
            "MCP server delivered: {mcp_body}"
        );
    }

    /// An empty resolved set yields no bundle rather than an empty tar — the
    /// caller skips delivery entirely.
    #[test]
    #[serial_test::parallel(env)]
    fn test_no_bundle_when_nothing_materializes() {
        let bundle = build_remote_extras_bundle(&[], AgentSoftware::Claude, "test").unwrap();
        assert!(bundle.is_none(), "empty effective set delivers no bundle");
    }

    /// The home-relative path normalizer refuses any entry that would escape
    /// the remote HOME (`..`, an absolute path, or a filesystem prefix) and
    /// strips the `./` prefix `append_dir_all(".", …)` emits — so a
    /// malformed/malicious bundle can never materialize outside the agent HOME
    /// (fail-closed).
    #[test]
    #[serial_test::parallel(env)]
    fn test_bundle_path_normalizer_refuses_escape() {
        use std::path::Path;

        assert_eq!(
            normalize_bundle_path(Path::new("./.claude/skills/acme/SKILL.md")).unwrap(),
            ".claude/skills/acme/SKILL.md"
        );
        assert_eq!(
            normalize_bundle_path(Path::new("./.mcp.json")).unwrap(),
            ".mcp.json"
        );

        for bad in ["../escape", "../../etc/passwd", "/etc/passwd", "a/../../b"] {
            let err = normalize_bundle_path(Path::new(bad))
                .expect_err(&format!("escaping path must be refused: {bad}"));
            assert!(
                err.to_string().contains("fail-closed"),
                "refusal is fail-closed for '{bad}': {err}"
            );
        }
    }
}
