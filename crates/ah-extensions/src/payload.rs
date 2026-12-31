// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Immutable declared-byte capture. Ambient authority is used only to acquire
//! the caller's root; every descendant is opened one component at a time with
//! no-follow semantics, and metadata is checked on the held handle.
//! See https://github.com/bytecodealliance/cap-std/tree/v4.0.3/cap-fs-ext
//! for the portable directory and open-options extensions. No plugin is run.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::fs::{Dir, OpenOptions};

use ah_config_types::extensions::{
    EXTENSION_MANIFEST_FILENAME, LEGACY_EXTRA_MANIFEST_FILENAME, select_manifest_filename,
};

use crate::schema::{Extension, ExtensionManifest};

const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
const MAX_FILE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_TOTAL_BYTES: u64 = 128 * 1024 * 1024;
const MAX_ENTRIES: usize = 4096;
const MAX_DEPTH: usize = 32;
const PAYLOAD_METADATA: &str = "payload-metadata.toml";
// Both manifest spellings are reserved: a payload file named after either one
// would be a second manifest once materialized next to the first.
const RESERVED: &[&str] = &[
    EXTENSION_MANIFEST_FILENAME,
    LEGACY_EXTRA_MANIFEST_FILENAME,
    "extra.sig",
    "publisher.toml",
    "publishers.toml",
    "revocations.toml",
    ".provenance.toml",
    PAYLOAD_METADATA,
    ".publishers.lock",
];

/// Portable spelling is deliberately stricter than a host filesystem. This
/// avoids case-fold, ADS, DOS device, short-name, and separator aliases when a
/// signed artifact moves between Windows and Unix. Capability scopes are a
/// separate logical grammar and are not changed by these filesystem rules.
pub(crate) fn validate_component(value: &str) -> Result<()> {
    ensure!(
        !value.is_empty() && value.len() <= 255,
        "invalid empty/long path component"
    );
    ensure!(
        value != "." && value != "..",
        "dot path component is forbidden"
    );
    ensure!(
        value
            .bytes()
            .all(|b| (b.is_ascii_graphic() || b == b' ') && !b"/\\:<>\"|?*~".contains(&b)),
        "path component has non-portable characters: {value}"
    );
    ensure!(!value.ends_with('.'), "trailing-dot path alias: {value}");
    ensure!(value.trim() == value, "edge-whitespace path alias: {value}");
    let stem = value.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    ensure!(
        !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$" | "CLOCK$"
        ) && !(stem.len() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && matches!(stem.as_bytes()[3], b'1'..=b'9')),
        "reserved device path: {value}"
    );
    Ok(())
}

pub(crate) fn validate_registry_component(value: &str) -> Result<()> {
    validate_component(value)?;
    ensure!(
        !RESERVED.contains(&value.to_ascii_lowercase().as_str()),
        "reserved registry name: {value}"
    );
    Ok(())
}

pub(crate) fn validate_path(value: &str) -> Result<()> {
    ensure!(
        value.split('/').count() <= MAX_DEPTH,
        "payload depth limit exceeded"
    );
    for component in value.split('/') {
        validate_component(component)?;
    }
    ensure!(
        !RESERVED
            .contains(&value.split('/').next().unwrap_or_default().to_ascii_lowercase().as_str()),
        "reserved payload destination: {value}"
    );
    Ok(())
}

fn check_metadata(metadata: &cap_std::fs::Metadata, directory: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use cap_std::fs::MetadataExt as WindowsMetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT: reject *all* tags, not just symlinks.
        ensure!(
            metadata.file_attributes() & 0x400 == 0,
            "reparse point is forbidden"
        );
    }
    ensure!(
        if directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        },
        "special file or wrong payload kind"
    );
    if !directory {
        // On Windows this must be metadata from an open file, not path stat.
        //
        // Name the numbers when this rejects. The guard has fired in CI on a
        // concurrently replaced `publishers.toml` whose only writer renames a
        // staged temp into place, and a rename cannot raise either inode's
        // link count, so the verdict alone could not separate a real alias
        // from a count the filesystem reported transiently. Reporting
        // st_nlink/st_dev/st_ino lets the next occurrence answer that from the
        // CI log, with no reproduction on that runner class. The verdict is
        // unchanged -- this only says what was measured. See issues/
        // 2026-10-20-the-extensions-trust-anchor-reader-rejects-a-concurrently-replaced-file.org
        #[cfg(unix)]
        ensure!(
            metadata.nlink() == 1,
            "hard-linked payload file is forbidden: st_nlink={} st_dev={} st_ino={}",
            metadata.nlink(),
            metadata.dev(),
            metadata.ino()
        );
        #[cfg(not(unix))]
        ensure!(
            metadata.nlink() == 1,
            "hard-linked payload file is forbidden"
        );
    }
    Ok(())
}

pub(crate) fn open_root(path: &Path) -> Result<Dir> {
    let root = Dir::open_ambient_dir(path, cap_std::ambient_authority())
        .with_context(|| format!("open Extension root {}", path.display()))?;
    check_metadata(
        &root.dir_metadata().context("inspect Extension root handle")?,
        true,
    )?;
    Ok(root)
}

pub(crate) fn child_dir(parent: &Dir, name: &str) -> Result<Dir> {
    validate_component(name)?;
    let child = parent
        .open_dir_nofollow(name)
        .with_context(|| format!("open no-follow payload directory {name}"))?;
    check_metadata(
        &child
            .dir_metadata()
            .with_context(|| format!("inspect payload directory {name}"))?,
        true,
    )?;
    Ok(child)
}

fn parent_dir(root: &Dir, path: &str, create: bool) -> Result<(Dir, String)> {
    let mut components = path.split('/').peekable();
    let mut parent = root.try_clone().context("clone payload parent handle")?;
    while let Some(component) = components.next() {
        validate_component(component)?;
        if components.peek().is_none() {
            return Ok((parent, component.to_string()));
        }
        if create {
            match parent.create_dir(component) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(error) => {
                    return Err(error)
                        .with_context(|| format!("create payload parent directory {component}"));
                }
            }
        }
        parent = child_dir(&parent, component)?;
    }
    bail!("empty payload path")
}

/// The manifest filename of the Extension rooted at `root`, chosen by the
/// shared rule in [`select_manifest_filename`]: `extension.toml`, else the
/// legacy `extra.toml`, refusing a root that carries both.
///
/// Presence is probed on the held root handle without following links, so any
/// directory entry of either name counts (a symlink included). The chosen file
/// is then read through [`read_file`], which rejects anything that is not a
/// regular file. Returns `Ok(None)` when neither name exists.
pub(crate) fn manifest_filename(root: &Dir) -> Result<Option<&'static str>> {
    let present = |name: &str| match root.symlink_metadata(name) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("inspect manifest entry {name}")),
    };
    let canonical = present(EXTENSION_MANIFEST_FILENAME)?;
    let legacy = present(LEGACY_EXTRA_MANIFEST_FILENAME)?;
    select_manifest_filename(canonical, legacy)
        .map_err(|ambiguous| crate::ExtensionError::Validation(ambiguous.to_string()).into())
}

/// The `name` in the manifest of the Extension rooted at `dir`, read as the loader
/// reads it. The rest of the manifest is not looked at.
pub(crate) fn manifest_name(dir: &Path) -> Result<String> {
    #[derive(serde::Deserialize)]
    struct Named {
        name: String,
    }
    let root = open_root(dir)?;
    let file = manifest_filename(&root)?.context("no manifest")?;
    let bytes = read_file(&root, file, MAX_MANIFEST_BYTES)?;
    let manifest: Named = toml::from_str(std::str::from_utf8(&bytes)?)?;
    Ok(manifest.name)
}

/// Read from a held regular-file handle. The bounded read also detects growth
/// after metadata inspection; no allocation trusts an untrusted file length.
pub(crate) fn read_file(root: &Dir, path: &str, limit: u64) -> Result<Vec<u8>> {
    read_captured_file(root, path, limit).map(|file| file.bytes)
}

struct CapturedFile {
    bytes: Vec<u8>,
    executable: bool,
}

fn read_captured_file(root: &Dir, path: &str, limit: u64) -> Result<CapturedFile> {
    read_file_inner(root, path, limit).map_err(|error| {
        if let Some(io) = error.downcast_ref::<std::io::Error>() {
            crate::ExtensionError::MissingPayload {
                path: path.into(),
                source: std::io::Error::new(io.kind(), format!("{error:#}")),
            }
            .into()
        } else {
            error
        }
    })
}

fn read_file_inner(root: &Dir, path: &str, limit: u64) -> Result<CapturedFile> {
    let (parent, name) = parent_dir(root, path, false)?;
    let mut options = OpenOptions::new();
    options.read(true).follow(FollowSymlinks::No);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        // A FIFO must not block before its held-handle type can be rejected.
        options.custom_flags(libc::O_NONBLOCK);
    }
    let file = parent
        .open_with(name, &options)
        .with_context(|| format!("open payload {path}"))?;
    let metadata = file.metadata()?;
    check_metadata(&metadata, false)?;
    #[cfg(unix)]
    let executable = {
        use cap_std::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    };
    #[cfg(not(unix))]
    let executable = false;
    ensure!(
        metadata.len() <= limit,
        "payload byte limit exceeded: {path}"
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= limit,
        "payload byte limit exceeded while reading: {path}"
    );
    Ok(CapturedFile { bytes, executable })
}

pub(crate) fn write_new(root: &Dir, path: &str, bytes: &[u8]) -> Result<()> {
    write_new_mode(root, path, bytes, false)
}

/// Open the small management-plane lock as a regular no-follow file. Keeping
/// its handle alive holds the OS lock; it never guards payload/runtime I/O.
pub(crate) fn publisher_lock(root: &Dir) -> Result<std::fs::File> {
    let file = open_publisher_lock_file(|options| root.open_with(".publishers.lock", options))
        .context("open publisher registration lock .publishers.lock")?;
    check_metadata(
        &file
            .metadata()
            .context("inspect publisher registration lock .publishers.lock")?,
        false,
    )?;
    let file = file.into_std();
    fs2::FileExt::lock_exclusive(&file)
        .context("acquire exclusive publisher registration lock .publishers.lock")?;
    Ok(file)
}

// Darwin can spuriously return ENOENT when openat(O_CREAT), without O_EXCL,
// races the first creation of a name. Avoid that kernel create-or-open path:
// https://github.com/golang/go/issues/81246
// https://github.com/Soph/macos-openat-enoent
// Existing locks take one open; first-creation contention takes at most three.
// A disappearing file or any non-contention error is terminal, never retried.
// The private opener keeps every operation on the caller's held root and lets
// tests interleave actual competing creation without timing assumptions.
fn open_publisher_lock_file(
    mut open: impl FnMut(&OpenOptions) -> std::io::Result<cap_std::fs::File>,
) -> std::io::Result<cap_std::fs::File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).follow(FollowSymlinks::No);
    match open(&options) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        result => return result,
    }
    options.create_new(true);
    match open(&options) {
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            // Another publisher created the lock. Do not truncate its bytes,
            // follow a replacement symlink, or recreate a removed entry.
            options.create_new(false);
            open(&options)
        }
        result => result,
    }
}

#[cfg(test)]
#[path = "publisher_lock_tests.rs"]
mod publisher_lock_tests;

fn write_new_mode(root: &Dir, path: &str, bytes: &[u8], executable: bool) -> Result<()> {
    let (parent, name) = parent_dir(root, path, true)?;
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).follow(FollowSymlinks::No);
    let mut file = parent
        .open_with(name, &options)
        .with_context(|| format!("create new payload file {path}"))?;
    file.write_all(bytes)
        .with_context(|| format!("write new payload file {path}"))?;
    #[cfg(unix)]
    {
        use cap_std::fs::PermissionsExt;
        // Preserve portable execution intent, never setuid/setgid or arbitrary
        // publisher permissions. Apply to this new held file, not a path.
        file.set_permissions(cap_std::fs::Permissions::from_mode(if executable {
            0o755
        } else {
            0o644
        }))
        .with_context(|| format!("set new payload file permissions {path}"))?;
    }
    #[cfg(not(unix))]
    let _ = executable;
    file.sync_all().with_context(|| format!("sync new payload file {path}"))?;
    Ok(())
}

#[derive(Clone)]
pub(crate) struct PayloadSnapshot {
    extra: Extension,
    /// The manifest filename the source tree used. [`Self::materialize`]
    /// writes the manifest back under the same name, so a capture/materialize
    /// round trip (publish, verified fetch, install) never renames it. The
    /// name is not part of the content address.
    manifest_filename: &'static str,
    files: BTreeMap<String, Vec<u8>>,
    directories: BTreeSet<String>,
    executables: BTreeSet<String>,
    portable_metadata: Option<Vec<u8>>,
}

/// This generated sidecar transports canonical Unix execution intent across
/// non-Unix filesystems. Its semantic set is authenticated by the v2 digest;
/// neither arbitrary permissions nor ambient executable-bit guesses are trust.
#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct PortableMetadata {
    schema_version: u32,
    executables: Vec<String>,
}

impl PortableMetadata {
    fn resolve(
        root: &Dir,
        capture: &Capture,
        required: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>> {
        let raw = match read_file(root, PAYLOAD_METADATA, MAX_MANIFEST_BYTES) {
            Ok(raw) => raw,
            Err(error)
                if error.chain().any(|cause| {
                    cause
                        .downcast_ref::<std::io::Error>()
                        .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
                }) =>
            {
                // Fresh source trees need not carry generated metadata. Typed
                // entrypoints provide portable execution intent on every OS.
                return Ok(capture.executables.union(required).cloned().collect());
            }
            Err(error) => return Err(error),
        };
        let metadata: Self = toml::from_str(std::str::from_utf8(&raw)?)?;
        ensure!(
            metadata.executables.len() <= MAX_ENTRIES,
            "executable metadata entry limit exceeded"
        );
        ensure!(
            metadata.schema_version == 1,
            "unknown portable payload metadata version"
        );
        let mut declared = BTreeSet::new();
        for path in metadata.executables {
            validate_path(&path)?;
            ensure!(
                capture.files.contains_key(&path),
                "executable marker must name a captured payload file: {path}"
            );
            ensure!(declared.insert(path), "duplicate executable marker");
        }
        ensure!(
            required.is_subset(&declared),
            "portable executable metadata omits a declared Active Proxy entrypoint"
        );
        #[cfg(unix)]
        ensure!(
            declared == capture.executables,
            "portable executable metadata disagrees with held file modes"
        );
        Ok(declared)
    }
}

// Never dump executable bytes, skill context, or accidental sensitive content.
impl std::fmt::Debug for PayloadSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PayloadSnapshot")
            .field("identity", &self.extra.version_identity())
            .field("files", &self.files.len())
            .finish_non_exhaustive()
    }
}

impl PayloadSnapshot {
    pub(crate) fn capture(path: &Path) -> Result<Self> {
        let root = open_root(path).map_err(|error| {
            if let Some(io) = error.downcast_ref::<std::io::Error>() {
                crate::ExtensionError::Io {
                    path: path.join(EXTENSION_MANIFEST_FILENAME),
                    source: std::io::Error::new(io.kind(), format!("{error:#}")),
                }
                .into()
            } else {
                error
            }
        })?;
        Self::capture_dir(&root)
    }

    pub(crate) fn capture_dir(root: &Dir) -> Result<Self> {
        // With neither manifest present, report the canonical name as missing:
        // that is the file a new Extension is expected to have.
        let manifest_filename = manifest_filename(root)?.unwrap_or(EXTENSION_MANIFEST_FILENAME);
        let manifest_bytes =
            read_file(root, manifest_filename, MAX_MANIFEST_BYTES).map_err(|error| {
                match error.downcast::<crate::ExtensionError>() {
                    Ok(crate::ExtensionError::MissingPayload { path, source }) => {
                        crate::ExtensionError::Io { path, source }.into()
                    }
                    Ok(other) => other.into(),
                    Err(error) => error,
                }
            })?;
        let raw = String::from_utf8(manifest_bytes)?;
        let manifest: ExtensionManifest =
            toml::from_str(&raw).map_err(crate::ExtensionError::Parse)?;
        manifest.validate()?;
        let mut capture = Capture::default();
        let mut declarations: Vec<&str> = manifest.skills.iter().map(|s| s.path.as_str()).collect();
        declarations.extend(manifest.readme.as_deref());
        declarations.extend(manifest.ui_plugins.iter().map(|p| p.path.as_str()));
        declarations.extend(manifest.active_proxy_plugins.iter().map(|p| p.manifest.as_str()));
        // `[[prompt_fragments]]`: a fragment file inside the payload and a
        // prompt program are payload files like a skill (an `ah-lib://` or
        // `ah-db://` fragment is resolved at assembly, not captured here).
        declarations.extend(manifest.prompt_fragments.iter().filter_map(|f| f.payload_path()));
        declarations.extend(manifest.prompt_fragments.iter().filter_map(|f| f.program.as_deref()));
        // `[[site_packs]]`: each pack's scripts and fixtures are payload, so
        // the Extension's content address and signature cover the code a
        // credentialed browser runs (`specs/Extensions.md` § "Site packs").
        // Two packs may share a fixture or a script file: each path is
        // declared once.
        let site_pack_paths: BTreeSet<&str> =
            manifest.site_packs.iter().flat_map(crate::site_pack::declared_paths).collect();
        declarations.extend(site_pack_paths.iter().copied());
        // Bound manifest-only work before reading any declared path. A large
        // list must not defer its limit until filesystem capture begins.
        ensure!(
            declarations.len() <= MAX_ENTRIES,
            "payload declaration entry limit exceeded"
        );
        // Reject overlapping ownership as well as file/directory aliases before
        // opening a declared path; iteration order must never choose a winner.
        let mut declared = BTreeSet::<String>::new();
        for path in declarations {
            validate_path(path)?;
            let folded = path.to_ascii_lowercase();
            ensure!(
                !overlapping_declaration(&declared, &folded),
                "overlapping payload declarations: {path}"
            );
            declared.insert(folded);
        }
        for path in manifest
            .skills
            .iter()
            .map(|s| s.path.as_str())
            .chain(manifest.readme.as_deref())
        {
            capture.file(root, path)?;
        }
        // Fragment text is not an ah-lib prompt asset: an include marker in a
        // fragment file is refused here, at install-time validation
        // (`specs/Extensions.md` § "`[[prompt_fragments]]`"), and fragment text
        // must be UTF-8 because it is prompt text.
        for fragment in &manifest.prompt_fragments {
            if let Some(path) = fragment.payload_path() {
                capture.file(root, path)?;
                let text = std::str::from_utf8(&capture.files[path]).map_err(|_| {
                    crate::ExtensionError::Validation(format!(
                        "extra '{}': prompt fragment '{}' file '{path}' is not UTF-8 text",
                        manifest.name, fragment.id
                    ))
                })?;
                if text.contains(crate::schema::AH_LIB_INCLUDE_MARKER) {
                    return Err(crate::ExtensionError::Validation(format!(
                        "extra '{}': prompt fragment '{}' file '{path}' contains an \
                         `<!-- ah-lib:include … -->` marker; include markers are an ah-lib \
                         prompt-asset mechanism and are not expanded in fragment text",
                        manifest.name, fragment.id
                    ))
                    .into());
                }
            }
            if let Some(program) = fragment.program.as_deref() {
                capture.file(root, program)?;
            }
        }
        for path in &site_pack_paths {
            // A fixture may be a file or a whole directory; a script is a
            // file (the capture of a directory where a script is declared
            // leaves the script missing, which the pack hash then refuses).
            let (parent, name) = parent_dir(root, path, false)?;
            let is_dir = parent
                .symlink_metadata(&name)
                .is_ok_and(|metadata| metadata.file_type().is_dir());
            if is_dir {
                capture.tree(&child_dir(&parent, &name)?, path)?;
            } else {
                capture.file(root, path)?;
            }
        }
        for pack in &manifest.site_packs {
            for script in &pack.scripts {
                ensure!(
                    capture.files.contains_key(&script.path),
                    "site pack '{}': script '{}' is not a file",
                    pack.name,
                    script.path
                );
            }
        }
        let mut ui_plugin_intents = std::collections::BTreeMap::new();
        let mut ui_plugin_ids = std::collections::BTreeMap::<String, String>::new();
        for plugin in &manifest.ui_plugins {
            let (parent, name) = parent_dir(root, &plugin.path, false)?;
            capture.tree(&child_dir(&parent, &name)?, &plugin.path)?;
            let manifest_path = format!("{}/ah-plugin.json", plugin.path);
            let bytes = capture.files.get(&manifest_path).ok_or_else(|| {
                crate::ExtensionError::MissingPayload {
                    path: manifest_path.clone().into(),
                    source: std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "ui_plugin is missing ah-plugin.json",
                    ),
                }
            })?;
            let plugin_manifest: serde_json::Value =
                serde_json::from_slice(bytes).with_context(|| {
                    format!(
                        "ui_plugin '{}' has an unparseable ah-plugin.json",
                        plugin.path
                    )
                })?;
            let plugin_id = plugin_manifest
                .get("id")
                .and_then(serde_json::Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "ui_plugin '{}' ah-plugin.json is missing a string 'id'",
                        plugin.path
                    )
                })?;
            // The plugin host runs a plugin under its manifest id, so two UI
            // plugins of one Extension sharing an id could not both run, and
            // a grant could not say which one it meant.
            if let Some((other, _)) = ui_plugin_ids.iter().find(|(_, id)| *id == plugin_id) {
                bail!(
                    "ui_plugins '{other}' and '{}' both declare ah-plugin.json id '{plugin_id}'",
                    plugin.path
                );
            }
            ui_plugin_ids.insert(plugin.path.clone(), plugin_id.to_string());
            // Its intent-form requests (`specs/Intents.md` § Capabilities):
            // captured from these bytes, never reopened from disk, and an
            // unknown form or scope fails the install here.
            let intents =
                crate::intent_requests::intent_requests_of_plugin_manifest(&plugin_manifest)
                    .with_context(|| {
                        format!(
                            "ui_plugin '{}' ah-plugin.json has an invalid capabilities.intents",
                            plugin.path
                        )
                    })?;
            if !intents.is_empty() {
                ui_plugin_intents.insert(plugin.path.clone(), intents);
            }
        }
        let mut active_proxy_inspection = Vec::new();
        // Executables the payload must carry with execution intent: Active
        // Proxy entrypoints (below) and prompt programs, which run under the
        // workflow-command contract by being executed directly.
        let mut active_executables: BTreeSet<String> =
            manifest.prompt_fragments.iter().filter_map(|f| f.program.clone()).collect();
        for part in &manifest.active_proxy_plugins {
            capture.file(root, &part.manifest)?;
            let bytes = &capture.files[&part.manifest];
            ensure!(
                bytes.len() as u64 <= MAX_MANIFEST_BYTES,
                "Active Proxy manifest byte limit exceeded"
            );
            let nested: crate::active_proxy::ActiveProxyManifest =
                toml::from_str(std::str::from_utf8(bytes)?)
                    .with_context(|| format!("parse Active Proxy part {}", part.id))?;
            let requests = crate::active_proxy::audit_requests(&nested)?;
            for (path, digest) in nested.entrypoints.iter().map(|e| (&e.path, &e.digest)).chain(
                nested
                    .resources
                    .iter()
                    .chain(nested.rules.iter().flat_map(|r| &r.compatibility_fixtures))
                    .map(|r| (&r.path, &r.digest)),
            ) {
                ensure!(
                    declared.len() < MAX_ENTRIES,
                    "payload declaration entry limit exceeded"
                );
                let folded = path.to_ascii_lowercase();
                ensure!(
                    !overlapping_declaration(&declared, &folded),
                    "overlapping payload declarations: {path}"
                );
                declared.insert(folded);
                capture.file(root, path)?;
                ensure!(
                    blake3::hash(&capture.files[path])
                        .to_hex()
                        .as_str()
                        .eq_ignore_ascii_case(digest),
                    "Active Proxy referenced digest mismatch: {path}"
                );
            }
            active_executables.extend(nested.entrypoints.iter().map(|e| e.path.clone()));
            let host_compatible = crate::active_proxy::host_compatible(&nested);
            active_proxy_inspection.push(crate::active_proxy::ActiveProxyInspection {
                id: part.id.clone(),
                manifest_path: part.manifest.clone(),
                manifest: nested,
                requests,
                host_compatible,
                state: crate::active_proxy::ActiveProxyAvailability::GrantBlockedRuntimeUnavailable,
            });
        }
        let mut address = crate::schema::compute_content_address(
            &raw,
            capture.files.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
        );
        let mut portable_metadata = None;
        if !manifest.ui_plugins.is_empty()
            || !manifest.active_proxy_plugins.is_empty()
            || manifest.readme.is_some()
            || !manifest.site_packs.is_empty()
            || !active_executables.is_empty()
        {
            capture.executables = PortableMetadata::resolve(root, &capture, &active_executables)?;
            // Dedicated entrypoints declare portable execution intent even when
            // captured on Windows. The signed manifest and v2 hash bind it;
            // no inferred PATH interpreter or changing broker grant is added.
            let metadata_bytes = toml::to_string(&PortableMetadata {
                schema_version: 1,
                executables: capture.executables.iter().cloned().collect(),
            })?
            .into_bytes();
            // Compact input (or Unix-inferred modes) can expand during
            // canonical serialization. Reject before signing/materializing an
            // artifact that our own bounded verifier could never read back.
            ensure!(
                metadata_bytes.len() as u64 <= MAX_MANIFEST_BYTES,
                "generated payload metadata byte limit exceeded"
            );
            portable_metadata = Some(metadata_bytes);
            // Deliberately no legacy fallback for incompletely signed code.
            // Skill-only manifests retain their original v1 framing/digest.
            let mut hasher = blake3::Hasher::new();
            hasher.update(b"ah.extra.complete-payload.v2");
            hasher.update(address.as_bytes());
            for directory in &capture.directories {
                hasher.update(b"ah.extra.directory.v2");
                hasher.update(&(directory.len() as u64).to_le_bytes());
                hasher.update(directory.as_bytes());
            }
            for executable in &capture.executables {
                hasher.update(b"ah.extra.executable.v2");
                hasher.update(&(executable.len() as u64).to_le_bytes());
                hasher.update(executable.as_bytes());
            }
            address = hasher.finalize().to_hex().to_string();
        } else {
            // Legacy v1 skill-only payloads are data, not executable authority.
            capture.executables.clear();
        }
        Ok(Self {
            extra: Extension::from_captured(
                manifest,
                raw,
                address,
                active_proxy_inspection,
                ui_plugin_intents,
                ui_plugin_ids,
            ),
            manifest_filename,
            files: capture.files,
            directories: capture.directories,
            executables: capture.executables,
            portable_metadata,
        })
    }

    pub(crate) fn extra(&self) -> &Extension {
        &self.extra
    }

    /// Captured payload bytes, keyed by package-relative path.
    pub(crate) fn files(&self) -> &BTreeMap<String, Vec<u8>> {
        &self.files
    }

    /// Package-relative paths whose canonical Unix execution intent is set.
    pub(crate) fn executables(&self) -> &BTreeSet<String> {
        &self.executables
    }

    pub(crate) fn materialize(&self, root: &Dir) -> Result<()> {
        ensure!(
            root.entries().context("enumerate payload destination")?.next().is_none(),
            "payload destination must be empty"
        );
        for directory in &self.directories {
            let (parent, name) = parent_dir(root, directory, true)?;
            match parent.create_dir(&name) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    child_dir(&parent, &name)?;
                }
                Err(e) => {
                    return Err(e).with_context(|| format!("create payload directory {directory}"));
                }
            }
        }
        for (path, bytes) in &self.files {
            write_new_mode(root, path, bytes, self.executables.contains(path))?;
        }
        if let Some(metadata) = &self.portable_metadata {
            write_new(root, PAYLOAD_METADATA, metadata)?;
        }
        write_new(
            root,
            self.manifest_filename,
            self.extra.raw_manifest().as_bytes(),
        )
    }
}

#[derive(Default)]
struct Capture {
    files: BTreeMap<String, Vec<u8>>,
    directories: BTreeSet<String>,
    aliases: BTreeMap<String, String>,
    bytes: u64,
    executables: BTreeSet<String>,
}

/// Check only bounded ancestor prefixes and the first possible descendant.
/// An adjacent lexical predecessor is insufficient: `a-b` sorts between the
/// ancestor `a` and `a/b`. Every candidate is already portable and depth-limited.
fn overlapping_declaration(declared: &BTreeSet<String>, path: &str) -> bool {
    if declared.contains(path) {
        return true;
    }
    for (offset, _) in path.match_indices('/') {
        if declared.contains(&path[..offset]) {
            return true;
        }
    }
    let descendants = format!("{path}/");
    declared
        .range(descendants.clone()..)
        .next()
        .is_some_and(|old| old.starts_with(&descendants))
}

impl Capture {
    fn register(&mut self, path: &str) -> Result<()> {
        validate_path(path)?;
        let mut prefix = String::new();
        for component in path.split('/') {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            let folded = prefix.to_ascii_lowercase();
            if let Some(existing) = self.aliases.get(&folded) {
                ensure!(existing == &prefix, "ambiguous payload alias: {prefix}");
            } else {
                ensure!(
                    self.aliases.len() < MAX_ENTRIES,
                    "payload entry limit exceeded"
                );
                self.aliases.insert(folded, prefix.clone());
            }
        }
        Ok(())
    }

    fn file(&mut self, root: &Dir, path: &str) -> Result<()> {
        self.file_at(root, path, path)
    }

    fn file_at(&mut self, root: &Dir, source: &str, destination: &str) -> Result<()> {
        self.register(destination)?;
        let file = read_captured_file(
            root,
            source,
            MAX_FILE_BYTES.min(MAX_TOTAL_BYTES - self.bytes),
        )?;
        self.bytes += file.bytes.len() as u64;
        if file.executable {
            self.executables.insert(destination.to_string());
        }
        ensure!(
            self.files.insert(destination.to_string(), file.bytes).is_none(),
            "duplicate payload file"
        );
        Ok(())
    }

    fn tree(&mut self, root: &Dir, path: &str) -> Result<()> {
        self.register(path)?;
        self.directories.insert(path.to_string());
        for entry in root.entries()? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 payload filename"))?;
            validate_component(&name)?;
            let destination = format!("{path}/{name}");
            // Entry type only selects the operation; the selected operation
            // checks the actual held handle and rejects replacement/link races.
            if entry.file_type()?.is_dir() {
                self.tree(&child_dir(root, &name)?, &destination)?;
            } else {
                self.file_at(root, &name, &destination)?;
            }
        }
        Ok(())
    }
}
