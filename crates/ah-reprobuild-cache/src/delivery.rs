// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore RUNQUOTA

//! Delivery bundles of the Reprobuild backend: `export`'s `delivery` and
//! `inspect` (cache backend schema revision 3;
//! `specs/Named-Starting-Points.md` § "Transport without images" →
//! "The Reprobuild backend's delivery"; campaign milestone NSP7).
//!
//! A delivery bundle carries a session's starting point to a target with no
//! Agent Harbor and no Reprobuild: Reprobuild's own workspace bundle
//! (`repro bundle create`, reprobuild-pm `spec/Workspace-Bundles.md`), whose
//! three halves are the software (the Nix closure of the workspace's
//! development shell and of the `repro` that restores it), the sources (the
//! checkouts of the selected repositories at their commits) and the native
//! store (the action-cache records and store contents of their build), with
//! what Agent Harbor's delivery needs around it:
//!
//! ```text
//! ah-delivery.json        the envelope: backend, tenant, artifacts,
//!                         repositories, roots, producer, activation
//! ah-restore.sh           the restore entry: puts the bootstrap tools on
//!                         PATH and runs the bundle's own restore.sh
//! ah-activate.sh          the environment a build in the workspace runs in
//! bootstrap/bin/{nix,zstd}  static tools for a target without Nix (optional)
//! bundle/ah-delivery/     the `repro bundle create` output
//! ```
//!
//! **What the artifacts are on the target.** A Reprobuild entry (the
//! declared outputs and key documents, [`crate::builder`]) is not something
//! `repro build` on a target can use: what it uses is the engine's own
//! records at the paths it builds at. So a delivery builds the artifacts'
//! repositories **in the layout** being delivered (the session's working
//! tree, a Reprobuild workspace), with the backend's store and action-cache
//! roots and the environment `ah-activate.sh` sets, and carries the records
//! of that build: a build of the same repositories on the target, in the
//! same environment, finds every action recorded and executes none. The
//! build is of exactly the artifacts' repositories at the artifacts'
//! revisions (checked before anything is built).
//!
//! **Path-locked.** Reprobuild's bundles restore only at the roots they were
//! made at (Store-Bundles §3): the workspace, the store, the action cache,
//! `/nix/store`, and the home directory the builds run with. The envelope
//! and `inspect` name them; Agent Harbor's target preparation creates them.
//! Relocation is not supported.
//!
//! **The selection.** `repro bundle create` takes one selector. A delivery
//! names exactly the artifacts' repositories with a project fragment it
//! writes into the workspace's `projects/` (untracked; the sources half
//! carries commits, not files) and removes afterwards; every other checkout
//! of the layout is excluded (R3-1), records, blobs and checkouts alike.

use crate::repro::ReproCli;
use ah_cache_algebra::CacheBackend;
use ah_cache_algebra::digest::hex_sha256;
use ah_cache_algebra::protocol::{
    Artifact, BackendDescription, BundleBackend, BundleManifest, BundleRoot, CombineParams,
    Compatibility, CompatibleParams, ContractOutcome, ContractParams, DeliveryParams, ErrorCode,
    ExportParams, ExportResult, ImportParams, ImportResult, InspectParams, Member, ProduceParams,
    ProtocolError, RestoreEntry, RootRole,
};
use ah_cache_algebra::reference::StoreBackend;
use ah_process_output::ReliableOutput;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The envelope's schema.
pub const ENVELOPE_SCHEMA: &str = "ah.reprobuild-delivery.v1";
/// The envelope's name at the bundle's root.
pub const ENVELOPE: &str = "ah-delivery.json";
/// The restore entry at the bundle's root.
pub const RESTORE_ENTRY: &str = "ah-restore.sh";
/// The activation script at the bundle's root, installed in the home root.
pub const ACTIVATE: &str = "ah-activate.sh";
/// The Reprobuild bundle's directory, relative to the bundle's root.
pub const REPRO_BUNDLE_DIR: &str = "bundle/ah-delivery";
/// The name the Reprobuild bundle is created under.
const REPRO_BUNDLE_NAME: &str = "ah-delivery";
/// The first bytes of a bundle of the shipped store format, which this
/// backend's plain `export` writes.
const STORE_BUNDLE_MAGIC: &[u8] = b"AH-CACHE-BUNDLE 1\n";
/// The schema of `repro bundle inspect --json` (RBC3 R3-7).
const INSPECT_SCHEMA: &str = "reprobuild.bundle-inspect.v1";

/// How deliveries are written.
#[derive(Clone, Debug)]
pub struct DeliveryConfig {
    /// A directory holding statically linked `nix` and `zstd` that a
    /// delivery bundle carries for a target without Nix
    /// (`bootstrap/bin/`). Without it the target must provide `nix-store`,
    /// `nix-hash` and `zstd` itself, and target preparation checks that.
    pub bootstrap_tools: Option<PathBuf>,
    /// `repro bundle create --zstd=<store path>`: the zstd a target without
    /// one realizes.
    pub zstd: Option<String>,
    /// The zstd level of the bundle's halves.
    pub compression_level: u32,
}

impl Default for DeliveryConfig {
    fn default() -> Self {
        Self {
            bootstrap_tools: None,
            zstd: None,
            compression_level: 3,
        }
    }
}

/// The Reprobuild backend: the store backend of [`crate::open`], plus the
/// delivery form of `export` and `inspect` over `repro bundle`.
pub struct ReprobuildBackend {
    inner: StoreBackend,
    repro: ReproCli,
    store_dir: PathBuf,
    action_cache: PathBuf,
    tool_provisioning: String,
    delivery: DeliveryConfig,
}

/// What every `repro bundle create` of one export shares: the home the
/// builds run with, the workspace, the selector naming the delivery's
/// repositories, and the `repro` package the bundle carries.
#[derive(Clone, Copy)]
struct Exporting<'a> {
    home: &'a Path,
    workspace: &'a Path,
    selector: &'a str,
    package: &'a Path,
}

/// The envelope of a delivery bundle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Envelope {
    /// Always [`ENVELOPE_SCHEMA`].
    pub schema: String,
    /// The backend that wrote it.
    pub backend: BundleBackend,
    /// The tenant of its artifacts.
    pub tenant: String,
    /// The artifacts, sorted.
    pub artifacts: Vec<String>,
    /// The repositories, sorted, with their layout paths.
    pub repositories: BTreeMap<String, Member>,
    /// Whether the workspace's development shell (the toolchain) travels.
    pub software: bool,
    /// The `repro` that made the bundle and restores it: version, revision.
    pub producer: Producer,
    /// The Reprobuild system directory (`x86_64-linux`).
    pub system: String,
    /// The roots, sorted.
    pub roots: Vec<BundleRoot>,
    /// Where `ah-activate.sh` is installed on the target.
    pub activate: String,
    /// The commands the restore entry needs on the target.
    pub requires: Vec<String>,
}

/// The `repro` that produced a bundle (R3-4: an import needs the same).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Producer {
    /// Its version.
    pub version: String,
    /// Its source revision.
    pub revision: String,
}

fn invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::InvalidRequest, message)
}

fn bundle_invalid(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::BundleInvalid, message)
}

fn internal(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::Internal, message)
}

fn unsupported(message: impl Into<String>) -> ProtocolError {
    ProtocolError::new(ErrorCode::DeliveryUnsupported, message)
}

impl ReprobuildBackend {
    /// The backend over `inner` (the store backend with the Reprobuild
    /// builder), running `repro`, with the action cache at `action_cache`
    /// inside `store_dir`.
    pub fn new(
        inner: StoreBackend,
        repro: ReproCli,
        store_dir: PathBuf,
        action_cache: PathBuf,
        tool_provisioning: Option<String>,
        delivery: DeliveryConfig,
    ) -> Self {
        Self {
            inner,
            repro,
            store_dir,
            action_cache,
            tool_provisioning: tool_provisioning.unwrap_or_else(|| "path".to_string()),
            delivery,
        }
    }

    /// The store backend underneath.
    pub fn store_backend(&self) -> &StoreBackend {
        &self.inner
    }

    /// The home directory delivery builds run with (a root of every
    /// delivery bundle).
    pub fn delivery_home(&self) -> PathBuf {
        self.store_dir.join("delivery").join("home")
    }

    fn identity(&self) -> Result<BundleBackend, ProtocolError> {
        let described = self.inner.describe()?;
        Ok(BundleBackend {
            name: described.name,
            version: described.version,
            mode: described.mode,
        })
    }

    /// The Nix store path whose `bin/repro` is the backend's `repro`: a
    /// delivery bundle carries it, because the target restores with the
    /// `repro` that made the bundle (R3-4).
    fn repro_package(&self) -> Result<PathBuf, ProtocolError> {
        let program = self.repro.program();
        let found = if program.contains('/') {
            PathBuf::from(program)
        } else {
            std::env::var_os("PATH")
                .and_then(|path| {
                    std::env::split_paths(&path)
                        .map(|dir| dir.join(program))
                        .find(|candidate| candidate.is_file())
                })
                .ok_or_else(|| unsupported(format!("{program} is not on PATH")))?
        };
        let resolved = std::fs::canonicalize(&found)
            .map_err(|e| unsupported(format!("{}: {e}", found.display())))?;
        let mut parts = resolved.components();
        let package: PathBuf = parts.by_ref().take(4).collect();
        if !package.starts_with("/nix/store") || !package.join("bin").join("repro").is_file() {
            return Err(unsupported(format!(
                "the backend's repro ({}) is not a Nix package; a delivery bundle carries the \
                 repro that restores it, so the backend must run a packaged one",
                resolved.display()
            )));
        }
        Ok(package)
    }

    /// A command with exactly the environment a delivery's `repro` runs in
    /// on the exporter: nothing inherited but `PATH` (the tools of the
    /// shell that captures the workspace's development environment).
    fn clean_command(&self, program: &str, home: &Path) -> Command {
        let mut command = Command::new(program);
        command.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        for (name, value) in base_environment(
            home,
            self.repro.store_root(),
            &self.action_cache,
            &self.tool_provisioning,
        ) {
            command.env(name, value);
        }
        command.stdin(Stdio::null());
        command
    }

    fn run(&self, mut command: Command, what: &str) -> Result<String, ProtocolError> {
        let output = command
            .reliable_output()
            .map_err(|e| internal(format!("cannot run {what}: {e}")))?;
        if !output.status.success() {
            return Err(ProtocolError::new(
                ErrorCode::BuildFailed,
                format!(
                    "{what} failed ({}): {}",
                    output.status,
                    tail(&format!(
                        "{}\n{}",
                        String::from_utf8_lossy(&output.stdout),
                        String::from_utf8_lossy(&output.stderr)
                    ))
                ),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    fn bundle_create(
        &self,
        at: &Exporting<'_>,
        out: &Path,
        name: &str,
        nix_only: bool,
    ) -> Result<PathBuf, ProtocolError> {
        let Exporting {
            home,
            workspace,
            selector,
            package,
        } = *at;
        let mut command = self.clean_command(self.repro.program(), home);
        command.current_dir(workspace).args([
            "bundle".to_string(),
            "create".to_string(),
            selector.to_string(),
            format!("--out={}", out.display()),
            format!("--name={name}"),
            format!("--workspace-root={}", workspace.display()),
            format!("--store-root={}", self.repro.store_root().display()),
            format!("--action-cache-root={}", self.action_cache.display()),
            format!("--repro={}", package.display()),
            format!("--level={}", self.delivery.compression_level),
        ]);
        if let Some(zstd) = &self.delivery.zstd {
            command.arg(format!("--zstd={zstd}"));
        }
        if nix_only {
            command.args(["--no-sources", "--no-native"]);
        }
        self.run(command, "repro bundle create")?;
        Ok(out.join(name))
    }

    /// The captured environment of the workspace's development shell (the
    /// `workspace:default` shell of the bundle's Nix half), or `None` when
    /// the workspace declares none. Captured once per flake and `repro`
    /// (`nix store add-file` makes the capture content addressed, so the
    /// final bundle carries the same file).
    fn shell_environment(
        &self,
        home: &Path,
        workspace: &Path,
        selector: &str,
        package: &Path,
        scratch: &Path,
    ) -> Result<Option<String>, ProtocolError> {
        if !workspace.join("flake.nix").is_file() {
            return Ok(None);
        }
        let mut key = Vec::new();
        for file in ["flake.nix", "flake.lock"] {
            key.extend(std::fs::read(workspace.join(file)).unwrap_or_default());
            key.push(0);
        }
        key.extend(package.display().to_string().as_bytes());
        let cache = self
            .store_dir
            .join("delivery")
            .join("shells")
            .join(format!("{}.json", &hex_sha256(&key)[..32]));
        if let Ok(text) = std::fs::read_to_string(&cache) {
            if let Ok(Some(env)) = serde_json::from_str::<Option<String>>(&text) {
                if Path::new(&env).is_file() {
                    return Ok(Some(env));
                }
            }
        }
        let at = Exporting {
            home,
            workspace,
            selector,
            package,
        };
        let probe = self.bundle_create(&at, &scratch.join("probe"), "probe", true)?;
        let latest = read_json(&system_dir(&probe)?.join("latest.json"))?;
        let env = latest
            .pointer("/halves/nix/shells/workspace:default/env")
            .and_then(Value::as_str)
            .map(str::to_string);
        if let Some(parent) = cache.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| internal(format!("{}: {e}", parent.display())))?;
        }
        std::fs::write(&cache, serde_json::to_string(&env).expect("json"))
            .map_err(|e| internal(format!("{}: {e}", cache.display())))?;
        Ok(env)
    }

    fn export_delivery(
        &self,
        params: &ExportParams,
        delivery: &DeliveryParams,
    ) -> Result<ExportResult, ProtocolError> {
        let destination = PathBuf::from(&params.destination);
        if !destination.is_absolute() {
            return Err(invalid(format!(
                "the destination {} is not absolute",
                params.destination
            )));
        }
        if destination.exists() {
            return Err(invalid(format!(
                "the destination {} exists",
                params.destination
            )));
        }
        let workspace = PathBuf::from(&delivery.workspace_root);
        if !workspace.is_absolute() || !workspace.is_dir() {
            return Err(invalid(format!(
                "the workspace root {} is not an absolute directory",
                delivery.workspace_root
            )));
        }
        let (tenant, artifacts, members) = self.artifacts_of(&params.artifacts)?;
        check_layout(&workspace, &members)?;
        // `repro bundle create` needs a development shell to carry (the
        // software a target without it builds with): refuse before
        // building anything when the workspace declares none.
        let declares_shell = workspace.join("flake.nix").is_file()
            || members
                .values()
                .any(|member| workspace.join(&member.path).join("flake.nix").is_file());
        if !declares_shell {
            return Err(unsupported(format!(
                "the workspace at {} declares no development shell (no flake.nix at its root or in \
                 a delivered repository), so a delivery would carry none of the software its build \
                 needs",
                workspace.display()
            )));
        }
        let package = self.repro_package()?;
        let home = self.delivery_home();
        let scratch_root = self.store_dir.join("delivery").join("scratch");
        std::fs::create_dir_all(&scratch_root)
            .and_then(|()| std::fs::create_dir_all(home.join("tmp")))
            .map_err(|e| internal(format!("{}: {e}", scratch_root.display())))?;
        let scratch = tempfile::Builder::new()
            .prefix("export-")
            .tempdir_in(&scratch_root)
            .map_err(|e| internal(format!("{}: {e}", scratch_root.display())))?;

        let selection = SelectionProject::write(&workspace, members.keys())?;
        let env_file =
            self.shell_environment(&home, &workspace, &selection.name, &package, scratch.path())?;
        let activate_target = home.join(ACTIVATE);
        let activation = activation_script(
            &home,
            self.repro.store_root(),
            &self.action_cache,
            &self.tool_provisioning,
            env_file.as_deref(),
            &package,
        );
        std::fs::write(&activate_target, &activation)
            .map_err(|e| internal(format!("{}: {e}", activate_target.display())))?;

        // The build whose records the bundle carries: exactly the
        // artifacts' repositories, in the layout, in the environment the
        // target will build in.
        for (id, member) in &members {
            let dir = workspace.join(&member.path);
            let mut command = self.clean_command("bash", &home);
            command.current_dir(&dir).args([
                "-c".to_string(),
                ". \"$0\" && exec repro build --write-report=\"$1\"".to_string(),
                activate_target.display().to_string(),
                scratch.path().join(format!("build-{id}.json")).display().to_string(),
            ]);
            self.run(command, &format!("the delivery build of {id}"))?;
        }

        let at = Exporting {
            home: &home,
            workspace: &workspace,
            selector: &selection.name,
            package: &package,
        };
        let made =
            self.bundle_create(&at, &scratch.path().join("out"), REPRO_BUNDLE_NAME, false)?;
        drop(selection);
        let inspected = self.repro_inspect(&made, &home)?;
        let system = inspected.system.clone();
        let roots = roots_of(&inspected, &home)?;
        let requires = requires(self.delivery.bootstrap_tools.is_some());
        let envelope = Envelope {
            schema: ENVELOPE_SCHEMA.to_string(),
            backend: self.identity()?,
            tenant,
            artifacts,
            repositories: members.clone(),
            software: env_file.is_some(),
            producer: inspected.producer.clone(),
            system: system.clone(),
            roots: roots.clone(),
            activate: activate_target.display().to_string(),
            requires: requires.clone(),
        };

        // The bundle's tree, then one file.
        let tree = scratch.path().join("tree");
        std::fs::create_dir_all(tree.join("bundle")).map_err(|e| internal(format!("{e}")))?;
        std::fs::rename(&made, tree.join(REPRO_BUNDLE_DIR))
            .map_err(|e| internal(format!("moving the bundle: {e}")))?;
        let write = |name: &str, bytes: &[u8]| {
            std::fs::write(tree.join(name), bytes).map_err(|e| internal(format!("{name}: {e}")))
        };
        write(
            ENVELOPE,
            &serde_json::to_vec_pretty(&envelope).expect("json"),
        )?;
        write(ACTIVATE, activation.as_bytes())?;
        write(RESTORE_ENTRY, restore_script(&envelope).as_bytes())?;
        if let Some(tools) = &self.delivery.bootstrap_tools {
            let bin = tree.join("bootstrap").join("bin");
            std::fs::create_dir_all(&bin).map_err(|e| internal(format!("{e}")))?;
            for tool in ["nix", "zstd"] {
                std::fs::copy(tools.join(tool), bin.join(tool)).map_err(|e| {
                    unsupported(format!(
                        "the bootstrap tool {}: {e}",
                        tools.join(tool).display()
                    ))
                })?;
            }
        }
        let mut tar = Command::new("tar");
        tar.args([
            "--sort=name",
            "--owner=0",
            "--group=0",
            "--numeric-owner",
            "-cf",
        ])
        .arg(&destination)
        .arg("-C")
        .arg(&tree)
        .arg(".");
        self.run(tar, "tar")?;
        let digest = file_digest(&destination)?;
        Ok(ExportResult {
            bundle: params.destination.clone(),
            digest,
            artifacts: envelope.artifacts,
        })
    }

    /// The tenant, the sorted identities and the repositories of
    /// `identities`, from this backend's store; refuses artifacts of more
    /// than one tenant or with disagreeing members.
    #[allow(clippy::type_complexity)]
    fn artifacts_of(
        &self,
        identities: &[String],
    ) -> Result<(String, Vec<String>, BTreeMap<String, Member>), ProtocolError> {
        let store = self.inner.store();
        let mut tenants = BTreeSet::new();
        let mut members: BTreeMap<String, Member> = BTreeMap::new();
        let mut sorted: Vec<String> = identities.to_vec();
        sorted.sort();
        sorted.dedup();
        if sorted.is_empty() {
            return Err(invalid("no artifact to deliver"));
        }
        for identity in &sorted {
            let artifact = store.artifact(identity)?;
            for entry in &artifact.entries {
                let manifest = store.entry(entry)?;
                tenants.insert(manifest.tenant.clone());
                for (id, member) in manifest.members {
                    if let Some(other) = members.insert(id.clone(), member.clone()) {
                        if other != member {
                            return Err(invalid(format!(
                                "the artifacts disagree on the revision or path of {id}"
                            )));
                        }
                    }
                }
            }
        }
        if tenants.len() != 1 {
            return Err(invalid(format!(
                "the artifacts are of {} tenants, and a delivery is for one",
                tenants.len()
            )));
        }
        Ok((tenants.into_iter().next().expect("one"), sorted, members))
    }

    fn repro_inspect(&self, bundle: &Path, home: &Path) -> Result<Inspected, ProtocolError> {
        let mut command = self.clean_command(self.repro.program(), home);
        command.current_dir("/").args(["bundle", "inspect", "--json"]).arg(bundle);
        let text = self.run(command, "repro bundle inspect").map_err(|e| {
            if e.code == ErrorCode::BuildFailed {
                bundle_invalid(e.message)
            } else {
                e
            }
        })?;
        parse_inspect(&text)
    }

    fn inspect_delivery(&self, params: &InspectParams) -> Result<BundleManifest, ProtocolError> {
        let bundle = Path::new(&params.bundle);
        let digest = file_digest(bundle)?;
        if digest != params.digest {
            return Err(bundle_invalid(format!(
                "the bundle's digest is {digest}, not the {} it was exported with",
                params.digest
            )));
        }
        let scratch_root = self.store_dir.join("delivery").join("scratch");
        std::fs::create_dir_all(&scratch_root)
            .map_err(|e| internal(format!("{}: {e}", scratch_root.display())))?;
        let scratch = tempfile::Builder::new()
            .prefix("inspect-")
            .tempdir_in(&scratch_root)
            .map_err(|e| internal(format!("{}: {e}", scratch_root.display())))?;
        // Everything but the Nix half's parts, which `repro bundle inspect`
        // does not read (it verifies the parts that carry `contents`).
        let mut tar = Command::new("tar");
        tar.arg("-xf").arg(bundle).arg("-C").arg(scratch.path()).args([
            "--no-same-owner",
            "--wildcards",
            "--exclude=./bundle/*/*/nix/*/part-*",
        ]);
        self.run(tar, "tar")
            .map_err(|e| bundle_invalid(format!("not a delivery bundle: {}", e.message)))?;
        let envelope: Envelope = serde_json::from_value(read_json(&scratch.path().join(ENVELOPE))?)
            .map_err(|e| bundle_invalid(format!("the envelope does not parse: {e}")))?;
        if envelope.schema != ENVELOPE_SCHEMA {
            return Err(bundle_invalid(format!(
                "unsupported envelope {}",
                envelope.schema
            )));
        }
        let identity = self.identity()?;
        // A bundle of this backend in another mode or version keys its
        // records differently: it is not this backend's to vouch for.
        if envelope.backend != identity {
            return Err(bundle_invalid(format!(
                "the bundle was written by {} {} ({}), not by this backend, {} {} ({})",
                envelope.backend.name,
                envelope.backend.version,
                envelope.backend.mode,
                identity.name,
                identity.version,
                identity.mode
            )));
        }
        // The backend's own validity check: Reprobuild's verification of the
        // bundle (part digests, `contents`, its id) and its manifest, which
        // must say what the envelope says.
        let inspected = self.repro_inspect(
            &scratch.path().join(REPRO_BUNDLE_DIR),
            &self.delivery_home(),
        )?;
        if inspected.producer != envelope.producer {
            return Err(bundle_invalid(format!(
                "the bundle was produced by repro {} {}, and its envelope names {} {}",
                inspected.producer.version,
                inspected.producer.revision,
                envelope.producer.version,
                envelope.producer.revision
            )));
        }
        let home = envelope
            .roots
            .iter()
            .find(|root| root.role == RootRole::Home)
            .map(|root| PathBuf::from(&root.path))
            .ok_or_else(|| bundle_invalid("the envelope names no home root"))?;
        // The restore entry installs the activation script as the target's
        // administrator: it must land directly in the home root, nowhere else.
        if Path::new(&envelope.activate).parent() != Some(home.as_path())
            || Path::new(&envelope.activate).file_name() != Some(std::ffi::OsStr::new(ACTIVATE))
        {
            return Err(bundle_invalid(format!(
                "the activation script {} is not {ACTIVATE} in the home root {}",
                envelope.activate,
                home.display()
            )));
        }
        if roots_of(&inspected, &home)? != envelope.roots {
            return Err(bundle_invalid("the bundle's roots are not the envelope's"));
        }
        let mut expected_members: BTreeSet<String> =
            envelope.repositories.values().map(|m| m.path.clone()).collect();
        expected_members.insert(".".to_string());
        let found: BTreeSet<String> = inspected.members.iter().cloned().collect();
        if found != expected_members {
            return Err(bundle_invalid(format!(
                "the bundle holds the checkouts {found:?}, and its envelope names {expected_members:?}"
            )));
        }
        // The artifacts are this store's, of the envelope's tenant and
        // repositories.
        let (tenant, artifacts, members) = self
            .artifacts_of(&envelope.artifacts)
            .map_err(|e| bundle_invalid(format!("the envelope's artifacts: {}", e.message)))?;
        if tenant != envelope.tenant
            || artifacts != envelope.artifacts
            || members != envelope.repositories
        {
            return Err(bundle_invalid(
                "the envelope's tenant or repositories are not those of its artifacts",
            ));
        }
        Ok(BundleManifest {
            backend: envelope.backend,
            tenant: envelope.tenant,
            artifacts: envelope.artifacts,
            repositories: envelope.repositories.keys().cloned().collect(),
            software: envelope.software,
            roots: envelope.roots,
            restore: Some(RestoreEntry {
                entry: RESTORE_ENTRY.to_string(),
                requires: envelope.requires,
            }),
            activate: Some(envelope.activate),
        })
    }
}

impl CacheBackend for ReprobuildBackend {
    fn describe(&self) -> Result<BackendDescription, ProtocolError> {
        self.inner.describe()
    }
    fn produce(&self, params: ProduceParams) -> Result<Artifact, ProtocolError> {
        self.inner.produce(params)
    }
    fn combine(&self, params: CombineParams) -> Result<Artifact, ProtocolError> {
        self.inner.combine(params)
    }
    fn compatible(&self, params: CompatibleParams) -> Result<Compatibility, ProtocolError> {
        self.inner.compatible(params)
    }
    fn contract(&self, params: ContractParams) -> Result<ContractOutcome, ProtocolError> {
        self.inner.contract(params)
    }
    fn export(&self, params: ExportParams) -> Result<ExportResult, ProtocolError> {
        match &params.delivery {
            Some(delivery) => self.export_delivery(&params, delivery),
            None => self.inner.export(params),
        }
    }
    fn import(&self, params: ImportParams) -> Result<ImportResult, ProtocolError> {
        if !is_store_bundle(Path::new(&params.bundle))? {
            return Err(invalid(
                "a delivery bundle is restored on its target by its restore entry, not imported \
                 into a backend's store",
            ));
        }
        self.inner.import(params)
    }
    fn inspect(&self, params: InspectParams) -> Result<BundleManifest, ProtocolError> {
        if is_store_bundle(Path::new(&params.bundle))? {
            self.inner.inspect(params)
        } else {
            self.inspect_delivery(&params)
        }
    }
}

fn is_store_bundle(path: &Path) -> Result<bool, ProtocolError> {
    let mut file = std::fs::File::open(path)
        .map_err(|e| bundle_invalid(format!("cannot read the bundle {}: {e}", path.display())))?;
    let mut head = vec![0u8; STORE_BUNDLE_MAGIC.len()];
    let read = file.read(&mut head).map_err(|e| bundle_invalid(format!("{e}")))?;
    Ok(read == head.len() && head == STORE_BUNDLE_MAGIC)
}

/// `sha256:<hex>` of a file, streamed.
fn file_digest(path: &Path) -> Result<String, ProtocolError> {
    ah_cache_algebra::digest::file_address(path)
        .map_err(|e| bundle_invalid(format!("cannot read the bundle {}: {e}", path.display())))
}

fn read_json(path: &Path) -> Result<Value, ProtocolError> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| bundle_invalid(format!("{}: {e}", path.display())))?;
    serde_json::from_str(&text).map_err(|e| bundle_invalid(format!("{}: {e}", path.display())))
}

/// The one system directory of a Reprobuild bundle directory.
fn system_dir(bundle: &Path) -> Result<PathBuf, ProtocolError> {
    let entries =
        std::fs::read_dir(bundle).map_err(|e| internal(format!("{}: {e}", bundle.display())))?;
    for entry in entries.flatten() {
        if entry.path().join("latest.json").is_file() {
            return Ok(entry.path());
        }
    }
    Err(internal(format!(
        "{} has no system directory",
        bundle.display()
    )))
}

/// What `repro bundle inspect --json` says.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Inspected {
    system: String,
    members: Vec<String>,
    producer: Producer,
    workspace_dir: String,
    store_root: String,
    action_cache_root: String,
    nix_store: String,
    workspace_roots: Vec<String>,
}

fn parse_inspect(text: &str) -> Result<Inspected, ProtocolError> {
    let value: Value = serde_json::from_str(text)
        .map_err(|e| bundle_invalid(format!("repro bundle inspect printed no JSON: {e}")))?;
    let field = |pointer: &str| -> Result<String, ProtocolError> {
        value
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::to_string)
            .ok_or_else(|| bundle_invalid(format!("the bundle's manifest has no {pointer}")))
    };
    if field("/schema")? != INSPECT_SCHEMA {
        return Err(bundle_invalid(format!(
            "the bundle's manifest is not {INSPECT_SCHEMA}"
        )));
    }
    let strings = |pointer: &str| -> Result<Vec<String>, ProtocolError> {
        value
            .pointer(pointer)
            .and_then(Value::as_array)
            .map(|items| items.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .ok_or_else(|| bundle_invalid(format!("the bundle's manifest has no {pointer}")))
    };
    // The system names a directory of the bundle and is written into the
    // restore entry: a plain `<arch>-<os>` word, nothing a shell interprets.
    let system = field("/system")?;
    if system.is_empty()
        || !system.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        return Err(bundle_invalid(format!(
            "the bundle's system {system:?} is not a system name"
        )));
    }
    Ok(Inspected {
        system,
        members: strings("/members")?,
        producer: Producer {
            version: field("/producer/version")?,
            revision: field("/producer/revision")?,
        },
        workspace_dir: field("/provision/workspaceDir")?,
        store_root: field("/provision/storeRoot")?,
        action_cache_root: field("/provision/actionCacheRoot")?,
        nix_store: field("/provision/nixStore")?,
        workspace_roots: strings("/provision/workspaceRoots")?,
    })
}

/// The roots of a delivery, sorted: Reprobuild's (Store-Bundles §3) and the
/// home directory its builds run with.
fn roots_of(inspected: &Inspected, home: &Path) -> Result<Vec<BundleRoot>, ProtocolError> {
    let mut roots = BTreeSet::new();
    let mut add = |role, path: &str| -> Result<(), ProtocolError> {
        if !path.starts_with('/') {
            return Err(bundle_invalid(format!("the root {path} is not absolute")));
        }
        roots.insert(BundleRoot {
            role,
            path: path.trim_end_matches('/').to_string(),
        });
        Ok(())
    };
    add(RootRole::Workspace, &inspected.workspace_dir)?;
    for root in &inspected.workspace_roots {
        add(RootRole::Workspace, root)?;
    }
    add(RootRole::Store, &inspected.store_root)?;
    add(RootRole::ActionCache, &inspected.action_cache_root)?;
    add(RootRole::Software, &inspected.nix_store)?;
    add(RootRole::Home, &home.display().to_string())?;
    Ok(roots.into_iter().collect())
}

/// The commands the restore entry needs on the target; with bootstrap tools
/// the bundle brings `nix-store`, `nix-hash` and `zstd` itself.
fn requires(bootstrap: bool) -> Vec<String> {
    let mut needed = vec!["bash", "tar", "sha256sum", "flock", "install", "env"];
    if !bootstrap {
        needed.extend(["nix-store", "nix-hash", "zstd"]);
    }
    needed.into_iter().map(str::to_string).collect()
}

/// Every repository is checked out in the layout at its path and at the
/// artifact's revision, and the workspace declares it.
fn check_layout(workspace: &Path, members: &BTreeMap<String, Member>) -> Result<(), ProtocolError> {
    for (id, member) in members {
        if !ah_cache_algebra::digest::safe_relative_path(&member.path) {
            return Err(invalid(format!(
                "{id}'s path {:?} is not a safe relative path",
                member.path
            )));
        }
        if !workspace.join("repos").join(format!("{id}.toml")).is_file() {
            return Err(invalid(format!(
                "the workspace at {} declares no repository {id} (repos/{id}.toml)",
                workspace.display()
            )));
        }
        let dir = workspace.join(&member.path);
        let output = Command::new("git")
            .arg("-C")
            .arg(&dir)
            .args(["rev-parse", "HEAD"])
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .stdin(Stdio::null())
            .reliable_output()
            .map_err(|e| internal(format!("git: {e}")))?;
        let head = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !output.status.success() || head != member.revision {
            return Err(invalid(format!(
                "{id} at {} is not checked out at the artifact's revision {} (found {:?})",
                dir.display(),
                member.revision,
                head
            )));
        }
    }
    Ok(())
}

/// The variables every `repro` of a delivery runs with, on the exporter and
/// on the target.
fn base_environment(
    home: &Path,
    store: &Path,
    action_cache: &Path,
    provisioning: &str,
) -> Vec<(String, String)> {
    let home = home.display().to_string();
    vec![
        ("HOME".into(), home.clone()),
        ("TMPDIR".into(), format!("{home}/tmp")),
        ("USER".into(), "root".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("XDG_CONFIG_HOME".into(), format!("{home}/.config")),
        ("XDG_CACHE_HOME".into(), format!("{home}/.cache")),
        ("XDG_DATA_HOME".into(), format!("{home}/.local/share")),
        ("XDG_STATE_HOME".into(), format!("{home}/.local/state")),
        ("REPRO_STORE_ROOT".into(), store.display().to_string()),
        (
            "REPROBUILD_ACTION_CACHE_ROOT".into(),
            action_cache.display().to_string(),
        ),
        ("REPRO_CACHE_DISABLE".into(), "1".into()),
        ("REPRO_DAEMON".into(), "off".into()),
        ("REPROBUILD_NO_RUNQUOTA".into(), "1".into()),
        ("REPRO_TOOL_PROVISIONING".into(), provisioning.into()),
        ("GIT_TERMINAL_PROMPT".into(), "0".into()),
    ]
}

fn quote(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// The environment a build in a delivered workspace runs in, on the
/// exporter (the delivery build) and on the target alike. Sourced by bash.
fn activation_script(
    home: &Path,
    store: &Path,
    action_cache: &Path,
    provisioning: &str,
    env_file: Option<&str>,
    package: &Path,
) -> String {
    let mut script = String::from(
        "# Generated by Agent Harbor's Reprobuild cache backend: the environment a\n\
         # build in this delivered workspace runs in, the same on the machine that\n\
         # made the bundle and on the target (specs/Named-Starting-Points.md,\n\
         # \"Transport without images\"). Source it with bash.\n",
    );
    for (name, value) in base_environment(home, store, action_cache, provisioning) {
        script.push_str(&format!("export {name}={}\n", quote(&value)));
    }
    script.push_str("mkdir -p \"$TMPDIR\"\n");
    if let Some(env) = env_file {
        // Works around a Reprobuild defect: the bundle's shell capture keeps
        // nix-shell's scratch-directory lines (`TMPDIR="$NIX_BUILD_TOP"`, a
        // fresh `mktemp -d` per activation), so a compile keyed on `TMPDIR`
        // never hits after a restore. reprobuild-pm
        // `issues/2026-11-21-a-workspace-bundles-captured-shell-gives-every-activation-a-fresh-tmpdir-so-a-compile-never-hits-after-restore.md`.
        // Remove this pin once the pinned `repro` drops those lines.
        script.push_str(&format!(
            "# The workspace's development shell, as the bundle carries it.\n\
             . {}\n\
             # The shell gives every activation a fresh temporary directory\n\
             # (NIX_BUILD_TOP), which a compiler reads; the build's own is fixed,\n\
             # or no record would ever match on another activation.\n\
             export TMPDIR={tmp} TMP={tmp} TEMP={tmp} TEMPDIR={tmp}\n",
            quote(env),
            tmp = quote(&format!("{}/tmp", home.display()))
        ));
    }
    script.push_str(&format!(
        "export PATH={}/bin:\"$PATH\"\n\
         ah_cc=\"$(command -v gcc || command -v cc || true)\"\n\
         if [ -n \"$ah_cc\" ]; then export REPRO_BOOTSTRAP_CC=\"$ah_cc\"; fi\n\
         unset ah_cc\n",
        quote(&package.display().to_string())
    ));
    script
}

/// The restore entry: run as the target's administrator from the unpacked
/// bundle's root. The bundle's own `restore.sh` verifies each half against
/// its digests and the producer before it writes anything (RBC3 R3-5).
fn restore_script(envelope: &Envelope) -> String {
    let root = |role| {
        envelope
            .roots
            .iter()
            .find(|r| r.role == role)
            .map(|r| r.path.clone())
            .unwrap_or_default()
    };
    let home = root(RootRole::Home);
    let checks: String = envelope
        .requires
        .iter()
        .map(|c| {
            format!(
                "command -v {q} >/dev/null 2>&1 || {{ echo 'ah-restore: {c} is missing' >&2; exit 3; }}\n",
                q = quote(c),
                c = c.replace('\'', "")
            )
        })
        .collect();
    format!(
        "#!/usr/bin/env bash\n\
         # Generated by Agent Harbor's Reprobuild cache backend: restores this\n\
         # delivery bundle on its target. Run as the administrator, from anywhere.\n\
         set -euo pipefail\n\
         here=\"$(cd \"$(dirname \"${{BASH_SOURCE[0]}}\")\" && pwd)\"\n\
         if [ -d \"$here/bootstrap/bin\" ]; then\n\
         \x20 chmod 0755 \"$here/bootstrap/bin/nix\" \"$here/bootstrap/bin/zstd\"\n\
         \x20 ln -sf nix \"$here/bootstrap/bin/nix-store\"\n\
         \x20 ln -sf nix \"$here/bootstrap/bin/nix-hash\"\n\
         \x20 export PATH=\"$here/bootstrap/bin:$PATH\"\n\
         fi\n\
         {checks}\
         export NIX_CONFIG='build-users-group ='\n\
         status=0\n\
         env -i PATH=\"$PATH\" HOME={home} TMPDIR=/tmp USER=root LANG=C.UTF-8 \\\n\
         \x20 NIX_CONFIG=\"$NIX_CONFIG\" REPRO_STORE_ROOT={store} REPROBUILD_ACTION_CACHE_ROOT={ac} \\\n\
         \x20 REPRO_CACHE_DISABLE=1 REPRO_BUNDLE_STRICT=1 REPRO_BUNDLE_LOG=\"$here/restore.log\" \\\n\
         \x20 bash \"$here/{bundle}/{system}/restore.sh\" \"$here/{bundle}\" --allow-dev-env || status=$?\n\
         if [ \"$status\" != 0 ]; then\n\
         \x20 echo \"ah-restore: the bundle's restore refused or failed (exit $status)\" >&2\n\
         \x20 tail -n 30 \"$here/restore.log\" >&2 || true\n\
         \x20 exit 4\n\
         fi\n\
         install -m 0644 \"$here/{activate_name}\" {activate}\n\
         echo 'ah-restore: restored'\n",
        home = quote(&home),
        store = quote(&root(RootRole::Store)),
        ac = quote(&root(RootRole::ActionCache)),
        bundle = REPRO_BUNDLE_DIR,
        system = envelope.system,
        activate_name = ACTIVATE,
        activate = quote(&envelope.activate),
    )
}

/// The project fragment naming a delivery's selection, removed when
/// dropped.
struct SelectionProject {
    name: String,
    path: PathBuf,
}

impl SelectionProject {
    fn write<'a>(
        workspace: &Path,
        repositories: impl Iterator<Item = &'a String>,
    ) -> Result<Self, ProtocolError> {
        let repositories: Vec<&String> = repositories.collect();
        let listed =
            repositories.iter().map(|id| format!("\"{id}\"")).collect::<Vec<_>>().join(", ");
        let name = format!("ah-delivery-{}", &hex_sha256(listed.as_bytes())[..16]);
        let dir = workspace.join("projects");
        if !dir.is_dir() {
            return Err(unsupported(format!(
                "the workspace at {} has no projects/ directory to name the delivery's selection in",
                workspace.display()
            )));
        }
        let path = dir.join(format!("{name}.toml"));
        std::fs::write(
            &path,
            format!(
                "schema = \"reprobuild.workspace.project.v1\"\n\n\
                 # Written by Agent Harbor for one delivery bundle, then removed.\n\
                 member_repos = [{listed}]\n\n[project]\nname = \"{name}\"\n"
            ),
        )
        .map_err(|e| internal(format!("{}: {e}", path.display())))?;
        Ok(Self { name, path })
    }
}

impl Drop for SelectionProject {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn tail(text: &str) -> String {
    let lines: Vec<&str> = text
        .split(['\n', '\r'])
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("warning:"))
        .collect();
    lines[lines.len().saturating_sub(25)..].join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_output_is_read_and_roots_follow_it() {
        let text = r#"{"schema":"reprobuild.bundle-inspect.v1","kind":"workspace","name":"p",
          "selector":"p","system":"x86_64-linux","members":[".","alpha"],
          "producer":{"version":"0.2.29","revision":"d2fc"},
          "provision":{"workspaceDir":"/w","nixStore":"/nix/store","storeRoot":"/s",
            "actionCacheRoot":"/a","workspaceRoots":["/w"]},
          "selection":{"exclude":["/w/gamma"],"include":[]},"halves":{},"bundleId":"x"}"#;
        let inspected = parse_inspect(text).expect("parse");
        assert_eq!(inspected.members, [".", "alpha"]);
        let roots = roots_of(&inspected, Path::new("/h")).expect("roots");
        let listed: Vec<(RootRole, &str)> =
            roots.iter().map(|r| (r.role, r.path.as_str())).collect();
        assert_eq!(
            listed,
            [
                (RootRole::Workspace, "/w"),
                (RootRole::Store, "/s"),
                (RootRole::ActionCache, "/a"),
                (RootRole::Software, "/nix/store"),
                (RootRole::Home, "/h"),
            ]
        );
        assert!(parse_inspect(&text.replace("bundle-inspect.v1", "other.v1")).is_err());
        assert!(parse_inspect(&text.replace("x86_64-linux", "x86_64-linux/../$(id)")).is_err());
        assert!(
            roots_of(
                &Inspected {
                    store_root: "relative".into(),
                    ..inspected
                },
                Path::new("/h")
            )
            .is_err()
        );
    }

    #[test]
    fn the_activation_fixes_the_temporary_directory_after_the_shell() {
        let script = activation_script(
            Path::new("/h"),
            Path::new("/s"),
            Path::new("/a"),
            "path",
            Some("/nix/store/x-env.sh"),
            Path::new("/nix/store/y-reprobuild"),
        );
        let shell = script.find(". '/nix/store/x-env.sh'").expect("sources the shell");
        let fixed = script.find("export TMPDIR='/h/tmp' TMP=").expect("fixes TMPDIR");
        assert!(shell < fixed, "{script}");
        assert!(script.contains("export REPRO_DAEMON='off'"));
        assert!(script.contains("export PATH='/nix/store/y-reprobuild'/bin:\"$PATH\""));
        let bare = activation_script(
            Path::new("/h"),
            Path::new("/s"),
            Path::new("/a"),
            "path",
            None,
            Path::new("/p"),
        );
        assert!(
            !bare.contains(" TEMP="),
            "no shell, nothing to undo: {bare}"
        );
    }
}
