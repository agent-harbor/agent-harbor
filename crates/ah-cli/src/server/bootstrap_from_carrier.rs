// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server bootstrap-from-carrier` — Phase-1 oneshot service.
//!
//! This subcommand is **not user-facing**. It is the `ExecStart` of the
//! `ah-bootstrap.service` systemd unit (and of the equivalent macOS
//! `LaunchDaemon`). It implements the first-boot lifecycle from
//! `specs/Cloud-VM-Bootstrap-Wire.md §§4,9`:
//!
//! 1. Locate the bootstrap payload by scanning the canonical in-guest
//!    read paths in order (cloud-init NoCloud user-data, QEMU `fw_cfg`
//!    sysfs, Tart virtio-fs share, Windows `ProgramData`).
//! 2. Parse the payload, validate `schema_version == 1`.
//! 3. Stage a service-owned redemption copy at
//!    `/var/lib/ah/enrollment-daemon/bootstrap.json` with mode `0600`
//!    (owner `ah-enroll` in production; the calling UID in test mode).
//! 4. Append the creator's break-glass SSH key to
//!    `~<ssh_user>/.ssh/authorized_keys`.
//! 5. Seed an entry into the daemon's `enrollments.toml`, keyed by a
//!    SHA-256 digest of the full normalized enrollment URL, with
//!    `bootstrap_source` pointing at the staged redemption copy.
//! 6. Scrub the carrier source (best-effort delete; full IMDS-leak
//!    guards land in BI3).
//! 7. Trigger `ah-enrollment-daemon.service` (also best-effort —
//!    systemd ordering already brings the daemon up via `Wants=`).
//!
//! The script is **idempotent**: if the service-owned redemption copy
//! already exists from a prior boot, the script logs `"already provisioned"`, parses the staged
//! payload, idempotently repairs the enrollment registry, and removes a matching transient
//! handoff left by a crash. The privileged creator-key write is retried only while that
//! root-owned handoff still authenticates the service-owned copy. Boot-restart and
//! snapshot-resume are not re-enrollment events.

use std::fs;
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use tracing::{info, warn};
use url::Url;

use ah_cloud_bootstrap::{
    BootstrapPayload, ENROLLMENT_BOOTSTRAP_STATE_PATH, GUEST_BOOTSTRAP_JSON_PATH, SCHEMA_VERSION,
    fetch_bootstrap_payload, nocloud, parse_second_stage,
};
#[cfg(unix)]
use ah_enroll_config::CURRENT_SCHEMA_VERSION;
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentSource, EnrollmentState, IdentityProviderKind,
};

/// Default install target for the service-owned redemption copy.
pub const DEFAULT_BOOTSTRAP_JSON_PATH: &str = ENROLLMENT_BOOTSTRAP_STATE_PATH;

/// Canonical transient handoff accepted as an inbound carrier.
pub const TRANSIENT_BOOTSTRAP_JSON_PATH: &str = GUEST_BOOTSTRAP_JSON_PATH;

/// Default install target for the enrollment-daemon registry.
pub const DEFAULT_ENROLLMENTS_TOML_PATH: &str = "/var/lib/ah/enrollment-daemon/enrollments.toml";

/// Carrier paths scanned in `§4` priority order. Tests override the
/// roots via env vars; production deployments use the absolute paths
/// hard-coded here.
const CARRIER_CLOUD_INIT_GLOB_ROOT: &str = "/var/lib/cloud/instances";
const CARRIER_FW_CFG_RAW: &str =
    "/sys/firmware/qemu_fw_cfg/by_name/opt/com.agent-harbor/bootstrap/raw";
const CARRIER_TART_SHARE: &str = "/Volumes/My Shared Files/ah-bootstrap/bootstrap.json";
const CARRIER_WINDOWS: &str = r"C:\ProgramData\AgentHarbor\bootstrap.json";

#[derive(Debug, Clone, Args)]
pub struct BootstrapFromCarrierArgs {
    /// Override the on-disk install path for the service-owned redemption copy
    /// (default `/var/lib/ah/enrollment-daemon/bootstrap.json`). Used by tests so each
    /// test process owns its own filesystem state.
    #[arg(long = "bootstrap-json")]
    pub bootstrap_json: Option<PathBuf>,

    /// Override the on-disk install path for `enrollments.toml`
    /// (default `/var/lib/ah/enrollment-daemon/enrollments.toml`).
    #[arg(long = "enrollments-toml")]
    pub enrollments_toml: Option<PathBuf>,

    /// Override `$HOME` for the `authorized_keys` write step. When
    /// unset, the script writes into the bootstrap's `creator.ssh_user`
    /// home directory as resolved by the OS. Tests set this to a
    /// tempdir so they don't touch the developer's real `$HOME`.
    #[arg(long = "home-dir")]
    pub home_dir: Option<PathBuf>,

    /// Skip the `chown ah-enroll:ah-enroll` step on the staged
    /// payload. Required for tests running as an unprivileged UID.
    /// Production deployments invoked via the systemd unit MUST NOT
    /// set this — the unit runs as `root` and the script's chown step
    /// is what gives the `ah-enroll` service user its read access.
    #[arg(long = "test-mode", hide = true)]
    pub test_mode: bool,

    /// Treat an absent carrier as a successful no-op.
    ///
    /// Recipe-built VMs and devcontainers can boot without a BI1
    /// enrollment carrier when the host drives setup over SSH or a
    /// container exec channel. Malformed carriers still fail loudly.
    #[arg(long = "allow-missing-carrier", hide = true)]
    pub allow_missing_carrier: bool,

    /// Install the creator's break-glass SSH key and do nothing else.
    ///
    /// The appliance runs this step independently of the TLS/database
    /// selection (specs/One-Click-Cloud-Launchers.md, Runtime Selection §4 item 3
    /// and §6), so that a boot whose selection was refused still lets the
    /// operator log in as `admin`. It stages nothing, seeds no registry and
    /// leaves the carrier in place for the enrolling step. An absent carrier is
    /// a no-op: the key of an earlier boot of the same instance is already on
    /// the root disk.
    #[arg(long = "creator-key-only")]
    pub creator_key_only: bool,
}

impl BootstrapFromCarrierArgs {
    /// Entrypoint invoked from `crates/ah-cli/src/server/mod.rs`.
    pub async fn run(self) -> Result<()> {
        // Resolve targets (env-vars trump CLI defaults so the systemd
        // unit can be reconfigured without rebuilding the binary; tests
        // use CLI flags directly).
        let bootstrap_json = self
            .bootstrap_json
            .clone()
            .or_else(|| std::env::var_os("AH_BOOTSTRAP_JSON_PATH").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_BOOTSTRAP_JSON_PATH));
        let enrollments_toml = self
            .enrollments_toml
            .clone()
            .or_else(|| std::env::var_os("AH_BOOTSTRAP_ENROLLMENTS_TOML_PATH").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from(DEFAULT_ENROLLMENTS_TOML_PATH));
        let test_mode = self.test_mode || std::env::var_os("AH_BOOTSTRAP_TEST_MODE").is_some();
        let allow_missing_carrier = self.allow_missing_carrier
            || std::env::var_os("AH_BOOTSTRAP_ALLOW_MISSING_CARRIER").is_some();

        if self.creator_key_only {
            return run_creator_key_only(&BootstrapTargets {
                bootstrap_json,
                enrollments_toml,
                home_dir: self.home_dir.clone(),
                test_mode,
                allow_missing_carrier,
            });
        }

        run_bootstrap(BootstrapTargets {
            bootstrap_json,
            enrollments_toml,
            home_dir: self.home_dir.clone(),
            test_mode,
            allow_missing_carrier,
        })
    }
}

/// Resolved on-disk install targets.
struct BootstrapTargets {
    bootstrap_json: PathBuf,
    enrollments_toml: PathBuf,
    home_dir: Option<PathBuf>,
    test_mode: bool,
    allow_missing_carrier: bool,
}

/// The selection-independent step: write the creator key of the launch's own
/// carrier. Service-owned staged state is never a source (it is writable by
/// `ah-enroll`, see `transient_handoff_state`), so with no carrier there is
/// nothing to install. Unlike `run_bootstrap` a failure to write the key is an
/// error here: this step is the operator's only way in after a refused
/// selection and its failure must be visible.
fn run_creator_key_only(targets: &BootstrapTargets) -> Result<()> {
    let Some(found) = locate_carrier(&targets.bootstrap_json, targets.test_mode)? else {
        info!("no bootstrap carrier found; creator key step skipped");
        return Ok(());
    };
    let payload = parse_carrier(&found)
        .with_context(|| format!("parse bootstrap from {}", found.source.display()))?;
    validate_schema_version(&payload)?;
    write_authorized_key(&payload, targets.home_dir.as_deref(), targets.test_mode)
        .context("install the creator key")?;
    info!(carrier = %found.source.display(), "creator key installed");
    Ok(())
}

fn run_bootstrap(targets: BootstrapTargets) -> Result<()> {
    // ---- Idempotency gate for an already staged redemption copy.
    //
    // A crash after staging but before registry seeding leaves this file in
    // place. Re-parse it and repair the registry. A matching root-owned
    // transient handoff may also complete the privileged creator-key step.
    if targets.bootstrap_json.exists() {
        let mut staged_file =
            prepare_existing_staged_payload(&targets.bootstrap_json, targets.test_mode)?;
        let payload = parse_canonical_payload(&mut staged_file, &targets.bootstrap_json)?;
        validate_schema_version(&payload)?;
        match transient_handoff_state(&targets.bootstrap_json, &payload, targets.test_mode)? {
            TransientHandoff::None => {}
            TransientHandoff::Matching(transient_handoff) => {
                // The staged file is writable by ah-enroll and must never, by
                // itself, authorize a later root process to modify another
                // account's authorized_keys. A matching root-owned transient
                // handoff proves the creator fields still came from this launch.
                if let Err(err) =
                    write_authorized_key(&payload, targets.home_dir.as_deref(), targets.test_mode)
                {
                    warn!(error = %err, "write_authorized_key recovery failed (continuing)");
                }
                scrub_transient_handoff(&transient_handoff)?;
            }
            TransientHandoff::Different {
                path,
                payload: new_launch,
            } => {
                // A retained volume attached to a new instance (decision L,
                // approved 2026-11-26 by operator, relayed by fm-mgr): the volume
                // is the identity, so its staged payload and registry are kept,
                // and the new launcher document's creator key is still
                // installed so that the operator can log in. The handoff is
                // root-owned and written by this launch's cloud-init, which is
                // what authorizes its creator fields. Its enrollment token is
                // not used: the volume is already enrolled.
                write_authorized_key(&new_launch, targets.home_dir.as_deref(), targets.test_mode)
                    .context("install the new launch's creator key")?;
                warn!(
                    handoff = %path.display(),
                    staged = %targets.bootstrap_json.display(),
                    "transient bootstrap handoff belongs to a different launch; \
                     kept the volume's staged state and installed the new creator key"
                );
                scrub_transient_handoff(&path)?;
            }
        }
        seed_enrollment_if_needed(&targets, &payload)?;
        trigger_daemon_if_needed(
            targets.test_mode,
            targets.bootstrap_json.parent().unwrap_or_else(|| Path::new(".")),
        );
        info!(
            path = %targets.bootstrap_json.display(),
            "already provisioned"
        );
        // Emit the marker the integration test greps for on stderr so
        // it shows up in journald even when tracing is at WARN level.
        #[allow(clippy::disallowed_methods)]
        {
            eprintln!("already provisioned");
        }
        return Ok(());
    }

    // ---- Discover the carrier.
    let found = match locate_carrier(&targets.bootstrap_json, targets.test_mode)? {
        Some(found) => found,
        None if targets.allow_missing_carrier => {
            info!("no bootstrap carrier found; optional bootstrap skipped");
            #[allow(clippy::disallowed_methods)]
            {
                eprintln!("no bootstrap carrier found; optional bootstrap skipped");
            }
            return Ok(());
        }
        None => bail!("no bootstrap carrier found in canonical §4 paths"),
    };

    let payload = parse_carrier(&found)
        .with_context(|| format!("parse bootstrap from {}", found.source.display()))?;

    // ---- Schema-version gate.
    validate_schema_version(&payload)?;
    validate_fresh_carrier_payload(&payload)?;

    // ---- Write the service-owned redemption copy with mode 0600.
    write_canonical_payload(&targets.bootstrap_json, &payload, targets.test_mode)
        .context("write canonical bootstrap.json")?;

    // ---- Append the break-glass SSH key.
    if let Err(err) = write_authorized_key(&payload, targets.home_dir.as_deref(), targets.test_mode)
    {
        // Best-effort; logged but not fatal — break-glass SSH is a
        // diagnostic aid, not a precondition for enrollment.
        warn!(error = %err, "write_authorized_key failed (continuing)");
    }

    // ---- Seed enrollments.toml.
    seed_enrollment_if_needed(&targets, &payload)?;

    // ---- Scrub the carrier source. BI2 removes the in-image temp
    // copy when applicable; BI3 then layers on the cloud-specific
    // IMDS-leak guards (Azure userData PUT, macOS virtio-fs unmount).
    // We never delete kernel-owned pseudo-files (`/sys/firmware/...`)
    // — those go away on reboot.
    if let Err(err) = scrub_carrier(&found) {
        warn!(error = %err, source = %found.source.display(), "scrub_carrier failed (continuing)");
    }

    // ---- BI3: post-write IMDS-leak guards keyed off the carrier kind
    // we discovered. macOS / Tart → unmount the virtio-fs share so no
    // later process can read it. Linux + cloud-init NoCloud → run the
    // Azure userData scrub (a no-op on non-Azure VMs by design). The
    // IMDS firewall itself is installed at boot by
    // ah-imds-firewall.service and not invoked from here.
    //
    // Tests opt in via AH_BOOTSTRAP_RUN_LEAK_GUARDS=1 — this lets the
    // BI3 `bootstrap_leak_smoke` test exercise the dispatch against
    // mock backends without modifying the BI2 tests' contract (those
    // still expect a pure --test-mode run that doesn't touch the
    // network or unmount real filesystems).
    let run_leak_guards =
        !targets.test_mode || std::env::var_os("AH_BOOTSTRAP_RUN_LEAK_GUARDS").is_some();
    if run_leak_guards {
        if let Err(err) = post_write_leak_guards(&found) {
            warn!(error = %err, "post_write_leak_guards failed (continuing)");
        }
    }

    // ---- Trigger ah-enrollment-daemon.service. Best-effort: systemd
    // unit-file ordering (`Wants=`) already pulls the daemon up; this
    // call exists so manual invocations work too. In test mode we skip
    // the systemctl call entirely.
    trigger_daemon_if_needed(
        targets.test_mode,
        targets.bootstrap_json.parent().unwrap_or_else(|| Path::new(".")),
    );

    info!(
        bootstrap_json = %targets.bootstrap_json.display(),
        enrollments_toml = %targets.enrollments_toml.display(),
        carrier = %found.source.display(),
        "bootstrap complete"
    );
    Ok(())
}

fn validate_schema_version(payload: &BootstrapPayload) -> Result<()> {
    if payload.schema_version == SCHEMA_VERSION {
        return Ok(());
    }
    // The systemd unit captures stderr → journal. The phrase
    // "unknown bootstrap schema version" is part of the operator-
    // facing contract (the BI2 integration tests assert on it).
    #[allow(clippy::disallowed_methods)]
    {
        eprintln!(
            "unknown bootstrap schema version {} (this binary supports {})",
            payload.schema_version, SCHEMA_VERSION
        );
    }
    bail!(
        "unknown bootstrap schema version {} (supported: {})",
        payload.schema_version,
        SCHEMA_VERSION
    )
}

fn validate_fresh_carrier_payload(payload: &BootstrapPayload) -> Result<()> {
    if payload.project_id.trim().is_empty() {
        bail!("fresh bootstrap carrier project_id must be non-empty");
    }
    Ok(())
}

fn parse_canonical_payload(reader: &mut fs::File, path: &Path) -> Result<BootstrapPayload> {
    let mut bytes = Vec::new();
    reader
        .read_to_end(&mut bytes)
        .with_context(|| format!("read canonical {}", path.display()))?;
    let mut value: serde_json::Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("parse canonical {}", path.display()))?;
    if let Some(root) = value.as_object_mut() {
        if let Some(authoritative_org) = root.get("org_id").cloned() {
            // Stale images may contain the briefly shipped post-redemption shape
            // with both `tenant_id` (carrier claim) and `org_id` (server result).
            // Normalize in memory so crash recovery can proceed; the daemon's next
            // state rewrite durably migrates the file to `tenant_id` only.
            root.insert("tenant_id".to_string(), authoritative_org);
            root.remove("org_id");
        }
    }
    serde_json::from_value(value).with_context(|| format!("parse canonical {}", path.display()))
}

fn seed_enrollment_if_needed(targets: &BootstrapTargets, payload: &BootstrapPayload) -> Result<()> {
    // `changed` is only consulted on unix (chown-after-write). Bind it on unix,
    // discard the return on Windows.
    let _changed = seed_enrollment(
        &targets.enrollments_toml,
        &targets.bootstrap_json,
        payload,
        targets.test_mode,
    )
    .context("seed enrollments.toml")?;

    Ok(())
}

fn trigger_daemon_if_needed(test_mode: bool, state_dir: &Path) {
    if !test_mode && std::env::var_os("AH_BOOTSTRAP_SKIP_DAEMON_TRIGGER").is_none() {
        if let Err(err) = trigger_enrollment_daemon(state_dir) {
            warn!(error = %err, "trigger_enrollment_daemon failed (continuing)");
        }
    }
}

// ---------------------------------------------------------------------------
// Carrier discovery
// ---------------------------------------------------------------------------

/// Where the payload was found, and which carrier shape it was in.
#[derive(Debug)]
struct FoundCarrier {
    source: PathBuf,
    kind: CarrierKind,
    bytes: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CarrierKind {
    /// `/var/lib/ah/bootstrap.json`, the external transient handoff.
    /// It is copied into the service-owned state directory and scrubbed.
    TransientHandoff,
    /// `/var/lib/cloud/instances/*/user-data.txt` — cloud-init NoCloud
    /// YAML wrapping the JSON in `write_files[0].content`.
    CloudInitUserData,
    /// `/sys/firmware/qemu_fw_cfg/by_name/opt/com.agent-harbor/bootstrap/raw`
    /// — raw JSON bytes.
    FwCfgRaw,
    /// `/Volumes/My Shared Files/ah-bootstrap/bootstrap.json` —
    /// macOS guest, Tart virtio-fs share. Plain JSON file.
    TartVirtioFs,
    /// `C:\ProgramData\AgentHarbor\bootstrap.json` — Windows guest.
    /// Plain JSON file (path-only support in BI2; Windows-side service
    /// landing is deferred).
    WindowsProgramData,
    /// A NoCloud ISO image. Recognized when the file starts with the
    /// ISO9660 system-area pattern. Used by the cloud-init-NoCloud
    /// carrier when the cloud delivers a seed.iso rather than parsed
    /// user-data.
    NoCloudIso,
    /// SC10: `AH_BOOTSTRAP_PAYLOAD_BASE64` env var holding a base64-
    /// encoded canonical `BootstrapPayload` JSON. Used by the
    /// devcontainer launch path so the host can deliver the BI1
    /// payload to the container without setting up a virtio-fs share
    /// or a bind-mount. Stored as a synthetic `source` path
    /// (`env://AH_BOOTSTRAP_PAYLOAD_BASE64`) for diagnostic logs.
    ContainerEnv,
}

fn locate_carrier(canonical_target: &Path, test_mode: bool) -> Result<Option<FoundCarrier>> {
    // SC10: in-container env-var carrier takes precedence over the
    // canonical §4 paths when set, so a launcher that delivers the BI1
    // payload as `--env AH_BOOTSTRAP_PAYLOAD_BASE64=…` doesn't need to
    // arrange any in-guest filesystem state. The decoded JSON is held
    // in `FoundCarrier.bytes`; we synthesize a stable source path
    // (`env://…`) so the scrub + leak-guard steps see something they
    // can NOOP on without crashing on a real fs entry.
    if let Some(b64) = std::env::var_os("AH_BOOTSTRAP_PAYLOAD_BASE64") {
        let s = b64.to_string_lossy();
        if !s.trim().is_empty() {
            return Ok(Some(decode_env_carrier(s.trim())?));
        }
    }

    // Env-var overrides for tests. Each takes a single absolute path
    // pointing at a file the test wrote.
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_CLOUD_INIT") {
        let p = PathBuf::from(path);
        if let Some(found) = read_optional_carrier(&p, CarrierKind::CloudInitUserData, test_mode)? {
            return Ok(Some(found));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_FW_CFG") {
        let p = PathBuf::from(path);
        if let Some(found) = read_optional_carrier(&p, CarrierKind::FwCfgRaw, test_mode)? {
            return Ok(Some(found));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_TART") {
        let p = PathBuf::from(path);
        if let Some(found) = read_optional_carrier(&p, CarrierKind::TartVirtioFs, test_mode)? {
            return Ok(Some(found));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_NOCLOUD_ISO") {
        let p = PathBuf::from(path);
        if let Some(found) = read_optional_carrier(&p, CarrierKind::NoCloudIso, test_mode)? {
            return Ok(Some(found));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_WINDOWS") {
        let p = PathBuf::from(path);
        if let Some(found) = read_optional_carrier(&p, CarrierKind::WindowsProgramData, test_mode)?
        {
            return Ok(Some(found));
        }
    }

    // The externally specified handoff is deliberately outside the long-lived
    // daemon's writable sandbox. The privileged oneshot stages it into the
    // service state directory and never retains this path as bootstrap_source.
    let transient_handoff = std::env::var_os("AH_BOOTSTRAP_TRANSIENT_JSON_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TRANSIENT_BOOTSTRAP_JSON_PATH));
    if transient_handoff != canonical_target {
        if let Some(found) =
            read_optional_carrier(&transient_handoff, CarrierKind::TransientHandoff, test_mode)?
        {
            return Ok(Some(found));
        }
    }
    // Generic "any path" override for non-Windows tests that don't want
    // to think about which carrier kind they're using.
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_PATH") {
        let p = PathBuf::from(path);
        let kind = guess_carrier_kind(&p);
        if let Some(found) = read_optional_carrier(&p, kind, test_mode)? {
            // Best-guess: dispatch by extension. `.iso` → NoCloud ISO;
            // `.json` → plain JSON; otherwise treat as cloud-init YAML.
            return Ok(Some(found));
        }
    }

    // Canonical §4 lookup order. Starting-point images may preserve
    // older cloud-init instance directories from image materialization
    // boots. Walk newest-first and ignore NoCloud user-data files that
    // are not AH bootstrap carriers instead of failing on the first
    // stale instance.
    let cloud_init_root = std::env::var_os("AH_BOOTSTRAP_CLOUD_INIT_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(CARRIER_CLOUD_INIT_GLOB_ROOT));
    for ci in find_cloud_init_user_data_candidates(&cloud_init_root)? {
        let carrier = read_carrier(&ci, CarrierKind::CloudInitUserData, test_mode)?;
        if let Err(err) = extract_inner_from_cloud_init(&carrier.bytes) {
            warn!(
                error = %err,
                source = %ci.display(),
                "skipping cloud-init user-data that is not an AH bootstrap carrier"
            );
            continue;
        }
        return Ok(Some(carrier));
    }
    let fw = Path::new(CARRIER_FW_CFG_RAW);
    if let Some(found) = read_optional_carrier(fw, CarrierKind::FwCfgRaw, test_mode)? {
        return Ok(Some(found));
    }
    let tart = Path::new(CARRIER_TART_SHARE);
    if let Some(found) = read_optional_carrier(tart, CarrierKind::TartVirtioFs, test_mode)? {
        return Ok(Some(found));
    }
    let win = Path::new(CARRIER_WINDOWS);
    if let Some(found) = read_optional_carrier(win, CarrierKind::WindowsProgramData, test_mode)? {
        return Ok(Some(found));
    }
    Ok(None)
}

/// Read a candidate without a check-then-open race. Only a real `ENOENT`
/// means "absent"; permission failures, dangling symlinks, and invalid file
/// types are present-but-inaccessible carriers and must remain fatal even when
/// the caller permits a genuinely missing carrier.
fn read_optional_carrier(
    path: &Path,
    kind: CarrierKind,
    test_mode: bool,
) -> Result<Option<FoundCarrier>> {
    match read_carrier(path, kind, test_mode) {
        Ok(found) => Ok(Some(found)),
        Err(error) if carrier_error_is_not_found(&error) => Ok(None),
        Err(error) => Err(error),
    }
}

fn carrier_error_is_not_found(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io_error| io_error.kind() == std::io::ErrorKind::NotFound)
    })
}

/// What a root-owned transient handoff next to staged state means.
enum TransientHandoff {
    /// No handoff is present.
    None,
    /// A crash left the handoff of the launch that staged the state.
    Matching(PathBuf),
    /// The handoff belongs to a different launch (a retained volume attached
    /// to a new instance). Carries its parsed payload.
    Different {
        path: PathBuf,
        payload: Box<BootstrapPayload>,
    },
}

/// Classify the transient handoff left next to staged state.
///
/// The handoff is read as a `TransientHandoff` carrier, which requires it to be
/// root-owned with mode 0600 and a single link, so its creator fields come from
/// this launch's cloud-init. A different payload is never enrolled with and
/// never silently ignored: the caller keeps the staged state and installs the
/// handoff's creator key.
fn transient_handoff_state(
    canonical_target: &Path,
    staged_payload: &BootstrapPayload,
    test_mode: bool,
) -> Result<TransientHandoff> {
    let transient_handoff = std::env::var_os("AH_BOOTSTRAP_TRANSIENT_JSON_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(TRANSIENT_BOOTSTRAP_JSON_PATH));
    if transient_handoff == canonical_target || !transient_handoff.is_file() {
        return Ok(TransientHandoff::None);
    }

    let transient_carrier =
        read_carrier(&transient_handoff, CarrierKind::TransientHandoff, test_mode)?;
    let transient_payload = parse_carrier(&transient_carrier)
        .context("parse transient bootstrap handoff during crash recovery")?;
    validate_schema_version(&transient_payload)?;
    if same_bootstrap_handoff(staged_payload, &transient_payload) {
        Ok(TransientHandoff::Matching(transient_handoff))
    } else {
        Ok(TransientHandoff::Different {
            path: transient_handoff,
            payload: Box::new(transient_payload),
        })
    }
}

fn scrub_transient_handoff(transient_handoff: &Path) -> Result<()> {
    fs::remove_file(transient_handoff)
        .with_context(|| format!("remove transient handoff {}", transient_handoff.display()))?;
    sync_parent_directory(transient_handoff)?;
    Ok(())
}

/// Decide whether mutable staged state originated from the transient handoff.
///
/// After successful redemption the daemon replaces tenant/project fields with
/// server authority and removes the JWT. The remaining immutable launch
/// fields, including VM id, creator key, server endpoint, and non-empty token
/// JTI, still bind the files strongly enough for delayed handoff cleanup.
fn same_bootstrap_handoff(staged: &BootstrapPayload, transient: &BootstrapPayload) -> bool {
    if staged == transient {
        return true;
    }
    staged.schema_version == transient.schema_version
        && staged.vm_id == transient.vm_id
        && staged.creator == transient.creator
        && staged.telemetry == transient.telemetry
        && staged.enrollment.server_url == transient.enrollment.server_url
        && staged.enrollment.fleet_url == transient.enrollment.fleet_url
        && staged.enrollment.server_spiffe_id == transient.enrollment.server_spiffe_id
        && staged.enrollment.server_tls_pin_sha256 == transient.enrollment.server_tls_pin_sha256
        && staged.enrollment.method == transient.enrollment.method
        && staged.enrollment.token.is_none()
        && transient.enrollment.token.is_some()
        && staged.enrollment.token_jti.as_deref().is_some_and(|jti| !jti.is_empty())
        && staged.enrollment.token_jti == transient.enrollment.token_jti
        && staged.enrollment.token_expires_at == transient.enrollment.token_expires_at
        && staged.enrollment.iid_attestor == transient.enrollment.iid_attestor
        && staged.enrollment.feature_set_hint == transient.enrollment.feature_set_hint
}

fn guess_carrier_kind(path: &Path) -> CarrierKind {
    match path.extension().and_then(|s| s.to_str()) {
        Some("iso") => CarrierKind::NoCloudIso,
        Some("json") => CarrierKind::TartVirtioFs,
        _ => CarrierKind::CloudInitUserData,
    }
}

fn read_carrier(path: &Path, kind: CarrierKind, test_mode: bool) -> Result<FoundCarrier> {
    #[cfg(unix)]
    let bytes = {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};

        let mut options = fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let mut file = options
            .open(path)
            .with_context(|| format!("open carrier without following links {}", path.display()))?;
        let metadata =
            file.metadata().with_context(|| format!("inspect carrier {}", path.display()))?;
        if !metadata.file_type().is_file() {
            bail!(
                "bootstrap carrier `{}` is not a regular file",
                path.display()
            );
        }
        if kind == CarrierKind::TransientHandoff && !test_mode {
            let mode = metadata.permissions().mode() & 0o777;
            validate_transient_handoff_metadata(path, metadata.uid(), mode, metadata.nlink())?;
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .with_context(|| format!("read carrier {}", path.display()))?;
        bytes
    };
    #[cfg(not(unix))]
    let bytes = fs::read(path).with_context(|| format!("read carrier {}", path.display()))?;
    #[cfg(not(unix))]
    let _ = test_mode;
    Ok(FoundCarrier {
        source: path.to_path_buf(),
        kind,
        bytes,
    })
}

#[cfg(unix)]
fn validate_transient_handoff_metadata(path: &Path, uid: u32, mode: u32, links: u64) -> Result<()> {
    if uid != 0 || mode != 0o600 || links != 1 {
        bail!(
            "transient bootstrap handoff `{}` must be an unaliased root-owned file with mode 0600 (uid={uid}, mode={mode:04o}, links={links})",
            path.display()
        );
    }
    Ok(())
}

/// SC10: decode the `AH_BOOTSTRAP_PAYLOAD_BASE64` env carrier into the
/// raw JSON bytes the rest of the pipeline expects. The base64 alphabet
/// is the standard one (RFC 4648); padding is optional so callers can
/// emit either `base64::STANDARD` or `base64::STANDARD_NO_PAD`.
fn decode_env_carrier(b64: &str) -> Result<FoundCarrier> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64))
        .context("decode AH_BOOTSTRAP_PAYLOAD_BASE64")?;
    Ok(FoundCarrier {
        source: PathBuf::from("env://AH_BOOTSTRAP_PAYLOAD_BASE64"),
        kind: CarrierKind::ContainerEnv,
        bytes,
    })
}

/// Scan `root/<instance-id>/user-data.txt` candidates newest-first.
///
/// Starting-point VM images intentionally preserve warmed workspace
/// state, and that can include cloud-init instance directories from
/// earlier image-build boots. The current session's NoCloud carrier is
/// the newest file; if timestamps are unavailable we keep a stable path
/// order for deterministic diagnostics.
fn find_cloud_init_user_data_candidates(root: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("scan cloud-init root {}", root.display()));
        }
    };
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in entries {
        let entry = entry?;
        let user_data = entry.path().join("user-data.txt");
        match fs::symlink_metadata(&user_data) {
            Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
                candidates.push(user_data);
            }
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("inspect cloud-init user-data {}", user_data.display())
                });
            }
        }
    }
    candidates.sort_by(|a, b| {
        let a_modified = fs::metadata(a)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        let b_modified = fs::metadata(b)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        b_modified.cmp(&a_modified).then_with(|| a.cmp(b))
    });
    Ok(candidates)
}

// ---------------------------------------------------------------------------
// Carrier parsing
// ---------------------------------------------------------------------------

/// Resolve the carrier into a [`BootstrapPayload`]. When the carrier
/// holds a [`SecondStageDescriptor`] (BI5 — Cloud-VM-Bootstrap-Wire.md
/// §5) instead of a full payload, this function performs the HTTPS
/// pickup against the descriptor's `pickup_url` and returns the
/// fetched payload. The second-stage fetch is gated behind
/// `AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH` so unit-mode tests can
/// short-circuit network access when desired.
fn parse_carrier(found: &FoundCarrier) -> Result<BootstrapPayload> {
    let inner = extract_inner_json(found)?;

    // BI5: detect the first-stage descriptor BEFORE attempting to
    // parse as a full payload. The discriminator is the top-level
    // `method: "second_stage"` field (BootstrapPayload has no such
    // top-level field — `enrollment.method` is nested).
    if let Some(descriptor) = parse_second_stage(&inner) {
        if std::env::var_os("AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH").is_some() {
            bail!(
                "carrier holds a second-stage descriptor but \
                 AH_BOOTSTRAP_SKIP_SECOND_STAGE_FETCH is set"
            );
        }
        info!(
            pickup_url = %descriptor.pickup_url,
            "carrier holds a second-stage descriptor; redeeming pickup token"
        );
        // The redeem call is async; run it on a freshly-built
        // single-thread runtime so we don't impose async lifecycle on
        // the rest of the (sync) bootstrap pipeline. Single-thread is
        // sufficient — this is one HTTPS request.
        let payload = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .context("build tokio runtime for second-stage pickup")?
            .block_on(fetch_bootstrap_payload(&descriptor, chrono::Utc::now()))
            .map_err(|e| anyhow!("second-stage pickup failed: {e}"))?;
        return Ok(payload);
    }

    // Otherwise the carrier IS a full payload.
    serde_json::from_slice(&inner).context("parse bootstrap JSON from carrier")
}

/// Extract the raw JSON bytes (a serialized [`BootstrapPayload`] or
/// [`SecondStageDescriptor`]) from a [`FoundCarrier`]. For
/// cloud-init-style carriers, this unwraps the YAML envelope; for
/// JSON-shaped carriers it returns the bytes verbatim.
fn extract_inner_json(found: &FoundCarrier) -> Result<Vec<u8>> {
    match found.kind {
        CarrierKind::CloudInitUserData => extract_inner_from_cloud_init(&found.bytes),
        CarrierKind::FwCfgRaw => Ok(found.bytes.clone()),
        CarrierKind::TransientHandoff
        | CarrierKind::TartVirtioFs
        | CarrierKind::WindowsProgramData
        | CarrierKind::ContainerEnv => Ok(found.bytes.clone()),
        CarrierKind::NoCloudIso => {
            let (_meta, user) = nocloud::parse_iso(&found.bytes)
                .ok_or_else(|| anyhow!("NoCloud ISO failed to parse"))?;
            extract_inner_from_cloud_init(&user)
        }
    }
}

/// Extract the canonical JSON bytes from cloud-init's `#cloud-config`
/// YAML wrapper that `ah-cloud-bootstrap::render_cloud_init_yaml`
/// produces.
fn extract_inner_from_cloud_init(bytes: &[u8]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(bytes).context("cloud-init user-data is not utf-8")?;
    let yaml_body = text.strip_prefix("#cloud-config\n").unwrap_or(text);
    let value: serde_yaml::Value =
        serde_yaml::from_str(yaml_body).context("parse cloud-config YAML")?;
    let content = value
        .get("write_files")
        .and_then(|v| v.as_sequence())
        .and_then(|s| s.first())
        .and_then(|m| m.get("content"))
        .and_then(|c| c.as_str())
        .ok_or_else(|| {
            anyhow!("cloud-config user-data missing write_files[0].content (BI1 shape)")
        })?;
    Ok(content.as_bytes().to_vec())
}

// ---------------------------------------------------------------------------
// Writers
// ---------------------------------------------------------------------------

fn write_canonical_payload(
    bootstrap_json: &Path,
    payload: &BootstrapPayload,
    test_mode: bool,
) -> Result<()> {
    if let Some(parent) = bootstrap_json.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    // Serialize with a trailing newline so editors don't mangle the
    // file when an operator opens it for diagnosis.
    let mut bytes =
        serde_json::to_vec_pretty(payload).context("serialize bootstrap payload as JSON")?;
    bytes.push(b'\n');

    // The directory is owned by the unprivileged service account in
    // production. A fixed `<path>.tmp` name would let that account pre-create
    // a symlink before this root oneshot runs. Use an unpredictable name and
    // create_new so the privileged writer never follows an existing entry.
    let parent = bootstrap_json.parent().context("bootstrap target has no parent directory")?;
    let tmp = parent.join(format!(
        ".bootstrap.json.{}.tmp",
        uuid::Uuid::new_v4().simple()
    ));
    let write_result = (|| -> Result<()> {
        let mut options = fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(&bytes).with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("fsync {}", tmp.display()))?;

        #[cfg(unix)]
        require_path_matches_open_file(&tmp, &file, "staged bootstrap temporary file")?;
        fs::rename(&tmp, bootstrap_json)
            .with_context(|| format!("rename to {}", bootstrap_json.display()))?;
        #[cfg(unix)]
        if !test_mode {
            // Keep the temporary inode root-owned until it is at its final
            // name. Chowning inside an ah-enroll-owned directory before the
            // rename would let that account race the privileged writer.
            chown_open_file_to_ah_enroll(&file)?;
        }
        #[cfg(not(unix))]
        let _ = test_mode;
        file.sync_all()
            .with_context(|| format!("fsync metadata {}", bootstrap_json.display()))?;
        #[cfg(unix)]
        require_path_matches_open_file(bootstrap_json, &file, "published staged bootstrap")?;
        sync_parent_directory(bootstrap_json)?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    write_result
}

#[cfg(unix)]
fn require_path_matches_open_file(
    path: &Path,
    expected: &fs::File,
    description: &str,
) -> Result<()> {
    use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _};
    let mut options = fs::OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC);
    let actual = options.open(path).with_context(|| {
        format!(
            "reopen {description} without following links {}",
            path.display()
        )
    })?;
    let expected_metadata =
        expected.metadata().with_context(|| format!("inspect {description}"))?;
    let actual_metadata = actual.metadata().with_context(|| format!("reinspect {description}"))?;
    if !actual_metadata.file_type().is_file()
        || actual_metadata.nlink() != 1
        || actual_metadata.dev() != expected_metadata.dev()
        || actual_metadata.ino() != expected_metadata.ino()
    {
        bail!("{description} was replaced or hard-linked during bootstrap");
    }
    Ok(())
}

fn prepare_existing_staged_payload(path: &Path, test_mode: bool) -> Result<fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, OpenOptionsExt as _, PermissionsExt as _};

        let mut options = fs::OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK);
        let file = options.open(path).with_context(|| {
            format!(
                "open staged payload without following links {}",
                path.display()
            )
        })?;
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect staged payload {}", path.display()))?;
        if !metadata.file_type().is_file() {
            bail!(
                "staged bootstrap payload `{}` is not a regular file",
                path.display()
            );
        }
        if metadata.nlink() != 1 {
            bail!(
                "staged bootstrap payload `{}` must not have hard-link aliases (links={})",
                path.display(),
                metadata.nlink()
            );
        }
        if !test_mode {
            let service_uid = lookup_uid("ah-enroll")
                .context("lookup ah-enroll UID (run the postinstall script first?)")?;
            if metadata.uid() != 0 && metadata.uid() != service_uid {
                bail!(
                    "staged bootstrap payload `{}` has unexpected owner uid {}",
                    path.display(),
                    metadata.uid()
                );
            }
        }
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 staged payload {}", path.display()))?;
        if !test_mode {
            chown_open_file_to_ah_enroll(&file)?;
        }
        file.sync_all()
            .with_context(|| format!("fsync staged payload metadata {}", path.display()))?;
        Ok(file)
    }
    #[cfg(not(unix))]
    {
        let _ = test_mode;
        fs::OpenOptions::new()
            .read(true)
            .open(path)
            .with_context(|| format!("open staged payload {}", path.display()))
    }
}

fn sync_parent_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        let parent = path
            .parent()
            .with_context(|| format!("{} has no parent directory", path.display()))?;
        fs::File::open(parent)
            .with_context(|| format!("open parent directory {}", parent.display()))?
            .sync_all()
            .with_context(|| format!("fsync parent directory {}", parent.display()))?;
    }
    #[cfg(not(unix))]
    let _ = path;
    Ok(())
}

#[cfg(unix)]
fn chown_open_file_to_ah_enroll(file: &fs::File) -> Result<()> {
    use std::os::fd::AsRawFd as _;

    let user_uid = lookup_uid("ah-enroll")
        .context("lookup ah-enroll UID (run the postinstall script first?)")?;
    let user_gid = lookup_gid("ah-enroll").context("lookup ah-enroll GID")?;
    // SAFETY: `file` owns a live descriptor for the create-new inode. Using
    // fchown avoids a path substitution race in the service-owned directory.
    let result = unsafe { libc::fchown(file.as_raw_fd(), user_uid, user_gid) };
    if result != 0 {
        return Err(std::io::Error::last_os_error())
            .context("fchown ah-enroll:ah-enroll staged payload");
    }
    Ok(())
}

#[cfg(unix)]
fn lookup_uid(name: &str) -> Result<u32> {
    use nix::unistd::User;
    let user = User::from_name(name)
        .with_context(|| format!("lookup user {name}"))?
        .ok_or_else(|| anyhow!("user {name} not found"))?;
    Ok(user.uid.as_raw())
}

#[cfg(unix)]
fn lookup_gid(name: &str) -> Result<u32> {
    use nix::unistd::Group;
    let group = Group::from_name(name)
        .with_context(|| format!("lookup group {name}"))?
        .ok_or_else(|| anyhow!("group {name} not found"))?;
    Ok(group.gid.as_raw())
}

/// Append the break-glass SSH key to `~<ssh_user>/.ssh/authorized_keys`.
fn write_authorized_key(
    payload: &BootstrapPayload,
    home_override: Option<&Path>,
    _test_mode: bool,
) -> Result<()> {
    let creator = &payload.creator;
    if creator.ssh_authorized_key.trim().is_empty() {
        return Ok(());
    }
    let home = if let Some(h) = home_override {
        h.to_path_buf()
    } else {
        // Resolve the user's home via the OS. On Linux this hits NSS;
        // on macOS it hits OpenDirectory. Tests pass `--home-dir`.
        resolve_home(&creator.ssh_user)?
    };
    let ssh_dir = home.join(".ssh");
    let auth_keys = ssh_dir.join("authorized_keys");

    // Assemble the line: `from="cidr1,cidr2" <key>` if a CIDR list is
    // present; otherwise just the key. Preserve any existing content.
    let mut line = String::new();
    if !creator.ssh_from_cidrs.is_empty() {
        line.push_str("from=\"");
        line.push_str(&creator.ssh_from_cidrs.join(","));
        line.push_str("\" ");
    }
    line.push_str(creator.ssh_authorized_key.trim());
    line.push('\n');

    #[cfg(unix)]
    let mut file = open_authorized_keys_beneath_home(&home)?;
    #[cfg(not(unix))]
    let mut file = {
        fs::create_dir_all(&ssh_dir).with_context(|| format!("create {}", ssh_dir.display()))?;
        fs::OpenOptions::new()
            .read(true)
            .append(true)
            .create(true)
            .open(&auth_keys)
            .with_context(|| format!("open {}", auth_keys.display()))?
    };
    fs2::FileExt::lock_exclusive(&file).with_context(|| format!("lock {}", auth_keys.display()))?;
    if !file
        .metadata()
        .with_context(|| format!("inspect {}", auth_keys.display()))?
        .file_type()
        .is_file()
    {
        bail!(
            "authorized-keys path `{}` is not a regular file",
            auth_keys.display()
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", auth_keys.display()))?;
    }
    let mut existing = String::new();
    file.read_to_string(&mut existing)
        .with_context(|| format!("read {}", auth_keys.display()))?;
    if existing.lines().any(|existing_line| existing_line == line.trim_end()) {
        file.sync_all().with_context(|| format!("fsync {}", auth_keys.display()))?;
        return Ok(());
    }
    file.seek(std::io::SeekFrom::End(0))
        .with_context(|| format!("seek {}", auth_keys.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("write {}", auth_keys.display()))?;
    file.sync_all().with_context(|| format!("fsync {}", auth_keys.display()))?;
    Ok(())
}

/// Open `authorized_keys` relative to pinned home and `.ssh` descriptors.
///
/// `O_NOFOLLOW` on the final file alone does not prevent the account owner
/// from swapping `.ssh` between validation and open. The `openat(2)` sequence
/// keeps every user-controlled directory component pinned for the complete
/// operation: <https://man7.org/linux/man-pages/man2/openat.2.html>.
#[cfg(unix)]
fn open_authorized_keys_beneath_home(home: &Path) -> Result<fs::File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd as _, FromRawFd as _};
    use std::os::unix::fs::OpenOptionsExt as _;

    let home_dir = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(home)
        .with_context(|| {
            format!(
                "open home directory without following links {}",
                home.display()
            )
        })?;
    // The account whose home this is must own what is written below. This
    // oneshot runs as root, and sshd reads `authorized_keys` while acting as
    // the authenticating user, so a root-owned 0600 file is unreadable to it
    // and key login is refused (the KVM boot check
    // `ah-oss-hub-appliance-boot-test` reproduces exactly that). The home
    // directory's own owner is the account the key is for.
    // https://man.openbsd.org/sshd_config#AuthorizedKeysFile
    let (owner_uid, owner_gid) = {
        use std::os::unix::fs::MetadataExt as _;
        let meta = home_dir
            .metadata()
            .with_context(|| format!("inspect home directory {}", home.display()))?;
        (meta.uid(), meta.gid())
    };
    let ssh_name = CString::new(".ssh").expect("static .ssh path has no NUL");
    // SAFETY: home_dir is a live directory descriptor and ssh_name is a
    // NUL-terminated single path component.
    let mkdir_result = unsafe { libc::mkdirat(home_dir.as_raw_fd(), ssh_name.as_ptr(), 0o700) };
    let created_ssh_dir = mkdir_result == 0;
    if !created_ssh_dir {
        let error = std::io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EEXIST) {
            return Err(error).with_context(|| format!("create {}/.ssh", home.display()));
        }
    }

    // SAFETY: arguments follow the same descriptor/component contract above.
    let ssh_fd = unsafe {
        libc::openat(
            home_dir.as_raw_fd(),
            ssh_name.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
        )
    };
    if ssh_fd < 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("open {}/.ssh without following links", home.display()));
    }
    // SAFETY: ssh_fd is newly returned and ownership transfers to File once.
    let ssh_dir = unsafe { fs::File::from_raw_fd(ssh_fd) };
    if created_ssh_dir {
        // SAFETY: ssh_dir is a live descriptor of the directory just created.
        if unsafe { libc::fchown(ssh_dir.as_raw_fd(), owner_uid, owner_gid) } != 0 {
            return Err(std::io::Error::last_os_error())
                .with_context(|| format!("hand {}/.ssh to its owner", home.display()));
        }
    }

    let auth_name = CString::new("authorized_keys").expect("static file name has no NUL");
    // SAFETY: ssh_dir is pinned, auth_name is one NUL-terminated component,
    // and O_NOFOLLOW rejects a final symlink.
    let auth_fd = unsafe {
        libc::openat(
            ssh_dir.as_raw_fd(),
            auth_name.as_ptr(),
            libc::O_RDWR
                | libc::O_APPEND
                | libc::O_CREAT
                | libc::O_NOFOLLOW
                | libc::O_CLOEXEC
                | libc::O_NONBLOCK,
            0o600,
        )
    };
    if auth_fd < 0 {
        return Err(std::io::Error::last_os_error()).with_context(|| {
            format!(
                "open {}/.ssh/authorized_keys without following links",
                home.display()
            )
        });
    }
    // SAFETY: auth_fd is newly returned and ownership transfers to File once.
    let auth_file = unsafe { fs::File::from_raw_fd(auth_fd) };
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = auth_file
            .metadata()
            .with_context(|| format!("inspect {}/.ssh/authorized_keys", home.display()))?;
        // Only a file this process owns and nobody else links to is handed over:
        // the account's own file is never touched, and handing a file to the
        // home's owner can only give that account access it was meant to have.
        // SAFETY: geteuid has no preconditions.
        let euid = unsafe { libc::geteuid() };
        if meta.is_file()
            && meta.nlink() == 1
            && meta.uid() == euid
            && (meta.uid() != owner_uid || meta.gid() != owner_gid)
        {
            // SAFETY: auth_file is a live descriptor of a regular file.
            if unsafe { libc::fchown(auth_file.as_raw_fd(), owner_uid, owner_gid) } != 0 {
                return Err(std::io::Error::last_os_error()).with_context(|| {
                    format!("hand {}/.ssh/authorized_keys to its owner", home.display())
                });
            }
        }
    }
    Ok(auth_file)
}

#[cfg(unix)]
fn resolve_home(user: &str) -> Result<PathBuf> {
    use nix::unistd::User;
    let u = User::from_name(user)
        .with_context(|| format!("lookup user {user}"))?
        .ok_or_else(|| anyhow!("user {user} not found"))?;
    Ok(u.dir)
}

#[cfg(not(unix))]
fn resolve_home(_user: &str) -> Result<PathBuf> {
    // Windows path landing is BI4. For BI2, callers must pass
    // `--home-dir`.
    bail!("resolve_home not implemented on this platform; pass --home-dir")
}

/// Seed (or update) a single entry in `enrollments.toml`. The entry is
/// keyed by either `enrollment.name` (if the spec ever adds it to
/// `EnrollmentDetails`) or a SHA-256 hash of the full normalized
/// `enrollment.server_url`. The `bootstrap_source` field points at the staged payload so the
/// daemon knows to redeem it on the first SVID-fetch attempt.
#[cfg(unix)]
struct SecureRegistryAccess {
    directory: fs::File,
    _lock: fs::File,
    file_name: std::ffi::CString,
    path: PathBuf,
}

#[cfg(unix)]
impl SecureRegistryAccess {
    fn acquire(path: &Path) -> Result<Self> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _};
        use std::os::unix::ffi::OsStrExt as _;
        use std::os::unix::fs::OpenOptionsExt as _;

        let parent = path.parent().context("enrollment registry path has no parent directory")?;
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
        let directory = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(parent)
            .with_context(|| {
                format!(
                    "open enrollment registry directory without following links {}",
                    parent.display()
                )
            })?;
        let file_name = path
            .file_name()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| anyhow!("enrollment registry path has no file name"))?;
        let file_name = std::ffi::CString::new(file_name.as_bytes())
            .context("enrollment registry file name contains NUL")?;
        let mut lock_bytes = b".".to_vec();
        lock_bytes.extend_from_slice(file_name.as_bytes());
        lock_bytes.extend_from_slice(b".bootstrap.lock");
        let lock_name = std::ffi::CString::new(lock_bytes).expect("derived lock name has no NUL");

        // SAFETY: directory is a live directory descriptor and lock_name is a
        // single NUL-terminated component. O_NOFOLLOW/O_NONBLOCK prevents a
        // service-owned symlink, FIFO, or device from redirecting/blocking root.
        let lock_fd = unsafe {
            libc::openat(
                directory.as_raw_fd(),
                lock_name.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_NONBLOCK
                    | libc::O_CLOEXEC,
                0o600,
            )
        };
        if lock_fd < 0 {
            return Err(std::io::Error::last_os_error()).with_context(|| {
                format!("open enrollment registry lock beneath {}", parent.display())
            });
        }
        // SAFETY: lock_fd is newly returned and ownership transfers once.
        let lock = unsafe { fs::File::from_raw_fd(lock_fd) };
        let lock_metadata = lock.metadata().context("inspect enrollment registry lock")?;
        use std::os::unix::fs::MetadataExt as _;
        if !lock_metadata.file_type().is_file() || lock_metadata.nlink() != 1 {
            bail!("enrollment registry lock must be an unaliased regular file");
        }
        fs2::FileExt::lock_exclusive(&lock).context("lock enrollment registry")?;

        Ok(Self {
            directory,
            _lock: lock,
            file_name,
            path: path.to_path_buf(),
        })
    }

    fn open_named(&self, name: &std::ffi::CStr, flags: libc::c_int) -> std::io::Result<fs::File> {
        use std::os::fd::{AsRawFd as _, FromRawFd as _};
        // SAFETY: self.directory and name satisfy openat's descriptor and
        // NUL-terminated-component requirements. Callers supply O_NOFOLLOW.
        let fd = unsafe { libc::openat(self.directory.as_raw_fd(), name.as_ptr(), flags, 0o600) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error());
        }
        // SAFETY: fd is newly returned and ownership transfers once.
        Ok(unsafe { fs::File::from_raw_fd(fd) })
    }

    fn load_or_default(&self, test_mode: bool) -> Result<EnrollmentRegistry> {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};

        let mut file = match self.open_named(
            &self.file_name,
            libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
        ) {
            Ok(file) => file,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(EnrollmentRegistry::default());
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "open enrollment registry without following links {}",
                        self.path.display()
                    )
                });
            }
        };
        let metadata = file
            .metadata()
            .with_context(|| format!("inspect enrollment registry {}", self.path.display()))?;
        if !metadata.file_type().is_file() || metadata.nlink() != 1 {
            bail!(
                "enrollment registry `{}` must be an unaliased regular file",
                self.path.display()
            );
        }
        if !test_mode {
            let service_uid = lookup_uid("ah-enroll")
                .context("lookup ah-enroll UID (run the postinstall script first?)")?;
            if metadata.uid() != 0 && metadata.uid() != service_uid {
                bail!(
                    "enrollment registry `{}` has unexpected owner uid {}",
                    self.path.display(),
                    metadata.uid()
                );
            }
        }

        let mut contents = String::new();
        file.read_to_string(&mut contents)
            .with_context(|| format!("read enrollment registry {}", self.path.display()))?;
        let registry: EnrollmentRegistry = toml::from_str(&contents)
            .with_context(|| format!("parse enrollment registry {}", self.path.display()))?;
        if registry.version > CURRENT_SCHEMA_VERSION {
            bail!(
                "unsupported enrollment registry schema version {} (supported: {})",
                registry.version,
                CURRENT_SCHEMA_VERSION
            );
        }

        file.set_permissions(fs::Permissions::from_mode(0o640))
            .with_context(|| format!("chmod 0640 enrollment registry {}", self.path.display()))?;
        if !test_mode {
            fchown_registry_file(&file)?;
        }
        file.sync_all()
            .with_context(|| format!("fsync enrollment registry {}", self.path.display()))?;
        self.require_named_file(&self.file_name, &file, "validated enrollment registry")?;
        Ok(registry)
    }

    fn save_atomic(&self, registry: &EnrollmentRegistry, test_mode: bool) -> Result<()> {
        use std::os::fd::AsRawFd as _;
        use std::os::unix::fs::PermissionsExt as _;

        if let Some(name) = &registry.default {
            if registry.get(name).is_none() {
                bail!("default enrollment `{name}` references no registry entry");
            }
        }
        let serialized = toml::to_string_pretty(registry).context("serialize enrollments.toml")?;
        let temp_name = std::ffi::CString::new(format!(
            ".enrollments.toml.{}.tmp",
            uuid::Uuid::new_v4().simple()
        ))
        .expect("generated enrollment temp name has no NUL");
        let mut temp_file = self
            .open_named(
                &temp_name,
                libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
            .with_context(|| {
                format!(
                    "create enrollment registry temporary file beneath {}",
                    self.path.display()
                )
            })?;
        let prepare_result = (|| -> Result<()> {
            temp_file
                .write_all(serialized.as_bytes())
                .context("write enrollment registry temporary file")?;
            temp_file
                .set_permissions(fs::Permissions::from_mode(0o640))
                .context("chmod 0640 enrollment registry temporary file")?;
            temp_file.sync_all().context("fsync enrollment registry temporary file")?;
            self.require_named_file(&temp_name, &temp_file, "enrollment registry temporary file")
        })();
        if let Err(error) = prepare_result {
            self.unlink_if_same_file(&temp_name, &temp_file);
            return Err(error);
        }

        // SAFETY: both names are single NUL-terminated components beneath the
        // same pinned directory. renameat replaces only that directory entry;
        // it never follows an attacker-controlled destination symlink.
        let rename_result = unsafe {
            libc::renameat(
                self.directory.as_raw_fd(),
                temp_name.as_ptr(),
                self.directory.as_raw_fd(),
                self.file_name.as_ptr(),
            )
        };
        if rename_result != 0 {
            let err = std::io::Error::last_os_error();
            self.unlink_if_same_file(&temp_name, &temp_file);
            return Err(err).with_context(|| {
                format!(
                    "atomically replace enrollment registry {}",
                    self.path.display()
                )
            });
        }
        self.require_named_file(&self.file_name, &temp_file, "published enrollment registry")?;
        if !test_mode {
            // Keep the temporary inode root-only until it has reached the final
            // name. fchown acts on the pinned descriptor, then the identity
            // check below detects a service-side unlink/substitution race.
            fchown_registry_file(&temp_file)?;
        }
        temp_file.sync_all().context("fsync enrollment registry ownership")?;
        self.require_named_file(&self.file_name, &temp_file, "owned enrollment registry")?;
        self.directory.sync_all().with_context(|| {
            format!(
                "fsync enrollment registry directory {}",
                self.path.display()
            )
        })?;
        Ok(())
    }

    fn require_named_file(
        &self,
        name: &std::ffi::CStr,
        expected: &fs::File,
        description: &str,
    ) -> Result<()> {
        use std::os::unix::fs::MetadataExt as _;
        let actual = self
            .open_named(
                name,
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
            .with_context(|| format!("reopen {description} without following links"))?;
        let expected_metadata =
            expected.metadata().with_context(|| format!("inspect {description}"))?;
        let actual_metadata =
            actual.metadata().with_context(|| format!("reinspect {description}"))?;
        if !actual_metadata.file_type().is_file()
            || actual_metadata.nlink() != 1
            || actual_metadata.dev() != expected_metadata.dev()
            || actual_metadata.ino() != expected_metadata.ino()
        {
            bail!("{description} was replaced or hard-linked during bootstrap");
        }
        Ok(())
    }

    fn unlink_if_same_file(&self, name: &std::ffi::CStr, expected: &fs::File) {
        use std::os::fd::AsRawFd as _;
        if self
            .require_named_file(name, expected, "failed enrollment registry temporary file")
            .is_ok()
        {
            // SAFETY: name is one component beneath the pinned directory. The
            // identity check above ensures cleanup cannot remove a replacement.
            let _ = unsafe { libc::unlinkat(self.directory.as_raw_fd(), name.as_ptr(), 0) };
        }
    }
}

#[cfg(unix)]
fn fchown_registry_file(file: &fs::File) -> Result<()> {
    use std::os::fd::AsRawFd as _;
    let user_uid = lookup_uid("ah-enroll")
        .context("lookup ah-enroll UID (run the postinstall script first?)")?;
    let group_gid = lookup_gid("ah-enroll-admin")
        .context("lookup ah-enroll-admin GID (run the postinstall script first?)")?;
    // SAFETY: file is a live descriptor for a validated, unaliased inode.
    let result = unsafe { libc::fchown(file.as_raw_fd(), user_uid, group_gid) };
    if result != 0 {
        return Err(std::io::Error::last_os_error())
            .context("fchown ah-enroll:ah-enroll-admin enrollment registry");
    }
    Ok(())
}

fn seed_enrollment(
    enrollments_toml: &Path,
    bootstrap_json: &Path,
    payload: &BootstrapPayload,
    test_mode: bool,
) -> Result<bool> {
    let name = derive_enrollment_name(&payload.enrollment.server_url)?;
    #[cfg(unix)]
    let secure_registry = SecureRegistryAccess::acquire(enrollments_toml)?;
    #[cfg(unix)]
    let mut registry = secure_registry.load_or_default(test_mode)?;
    #[cfg(not(unix))]
    let mut registry = {
        let _ = test_mode;
        EnrollmentRegistry::load_or_default(enrollments_toml)
            .with_context(|| format!("load {}", enrollments_toml.display()))?
    };
    let entry = EnrollmentEntry {
        name: name.clone(),
        remote_server: payload.enrollment.server_url.clone(),
        // SC3: thread the BootstrapPayload's optional fleet_url into
        // the on-disk enrollment entry so the in-VM enrollment-daemon
        // dials the right address for the long-lived QUIC channel.
        fleet_url: payload.enrollment.fleet_url.clone(),
        identity_provider: IdentityProviderKind::Spiffe,
        identity_spiffe_socket: None,
        identity_cert: None,
        identity_key: None,
        identity_vault_addr: None,
        identity_vault_mount: None,
        identity_vault_role: None,
        identity_vault_token: None,
        identity_exec_command: None,
        bootstrap_source: Some(bootstrap_json.to_path_buf()),
        state: EnrollmentState::Active,
        // Executor-Enrollment.md §2.4.4: a carrier-seeded cloud VM was placed
        // in the fleet by an operator (§3.7), not by a signed-in user's
        // daemon, so the row is operator-owned.
        source: EnrollmentSource::Operator,
        last_error: None,
        operations_config: None,
    };
    let mut changed = match registry.get(&name) {
        Some(existing) if existing == &entry => false,
        _ => {
            registry.upsert(entry);
            true
        }
    };
    if registry.default.is_none() {
        registry.set_default(&name)?;
        changed = true;
    }
    if !changed {
        return Ok(false);
    }
    #[cfg(unix)]
    secure_registry.save_atomic(&registry, test_mode)?;
    #[cfg(not(unix))]
    registry
        .save_atomic(enrollments_toml)
        .with_context(|| format!("save {}", enrollments_toml.display()))?;
    Ok(true)
}

/// Stable filesystem-safe enrollment name derived from the complete endpoint.
///
/// Hashing the normalized full URL keeps two access points on different paths
/// of one host from silently replacing each other's registry entries.
fn derive_enrollment_name(server_url: &str) -> Result<String> {
    let url = Url::parse(server_url)
        .with_context(|| format!("parse enrollment server_url {server_url}"))?;
    url.host_str()
        .ok_or_else(|| anyhow!("enrollment server_url {server_url} has no host"))?;
    use sha2::{Digest as _, Sha256};
    Ok(format!(
        "bootstrap-{}",
        hex::encode(Sha256::digest(url.as_str().as_bytes()))
    ))
}

// ---------------------------------------------------------------------------
// Scrub
// ---------------------------------------------------------------------------

fn scrub_carrier(found: &FoundCarrier) -> Result<()> {
    match found.kind {
        // sysfs-backed virtual file; deleting is not meaningful.
        CarrierKind::FwCfgRaw => Ok(()),
        // SC10: the env-var carrier has no on-disk source. The
        // ah-cloud-bootstrap §9 contract still wants `AH_BOOTSTRAP_*`
        // env vars unset after the carrier is consumed so the
        // in-container enrollment-daemon doesn't inherit them; we
        // remove the var from the current process here. Other
        // processes in the container can still observe it until they
        // exec — that hygiene story is owned by the launcher
        // (which only sets the env var on the bootstrap process).
        CarrierKind::ContainerEnv => {
            // SAFETY: `remove_var` is `unsafe` since Rust 1.81 because
            // mutating libc env mid-thread can race; the bootstrap
            // oneshot is single-threaded at this point so the call is
            // sound.
            #[allow(unused_unsafe)]
            unsafe {
                std::env::remove_var("AH_BOOTSTRAP_PAYLOAD_BASE64");
            }
            Ok(())
        }
        // For the others, delete the file. The mountpoint itself
        // (virtio-fs share, cloud-init instance dir) is owned by other
        // code and we don't touch it.
        CarrierKind::TransientHandoff
        | CarrierKind::CloudInitUserData
        | CarrierKind::TartVirtioFs
        | CarrierKind::WindowsProgramData
        | CarrierKind::NoCloudIso => {
            if found.source.exists() {
                fs::remove_file(&found.source)
                    .with_context(|| format!("delete carrier {}", found.source.display()))?;
            }
            Ok(())
        }
    }
}

// ---------------------------------------------------------------------------
// BI3: post-write IMDS-leak guards
// ---------------------------------------------------------------------------

/// Dispatch the carrier-specific post-write guard. The IMDS firewall
/// itself is installed at boot by `ah-imds-firewall.service`; this
/// function only runs the *per-carrier* cleanup that has to happen
/// immediately after the bootstrap payload is on disk:
///
///   - macOS / Tart virtio-fs: unmount the `ah-bootstrap` share so no
///     subsequent process can read the carrier file via the share root.
///   - Linux / cloud-init: invoke `scrub-azure-userdata.sh`. The script
///     detects non-Azure VMs and exits 0; on Azure it issues the
///     IMDSv2 PUT that clears the `userData` field.
///   - Other Linux carriers (`fw_cfg`, NoCloud ISO): no in-VM scrub is
///     possible; the IMDS firewall is the only guard. These return
///     `Ok(())` so callers don't log a spurious warning.
///   - Windows: a stub for now (Windows-guest milestone owns the SCM
///     equivalent). Returns `Ok(())`.
fn post_write_leak_guards(found: &FoundCarrier) -> Result<()> {
    match found.kind {
        CarrierKind::TartVirtioFs => unmount_tart_share(&found.source),
        CarrierKind::CloudInitUserData | CarrierKind::NoCloudIso => run_scrub_azure_userdata(),
        CarrierKind::TransientHandoff | CarrierKind::FwCfgRaw | CarrierKind::WindowsProgramData => {
            Ok(())
        }
        // SC10: containers don't ship IMDS endpoints reachable from
        // within the container (Docker doesn't expose 169.254.x.x by
        // default; podman is equivalent). The env-var carrier is
        // already scrubbed in `scrub_carrier`; nothing else to do.
        CarrierKind::ContainerEnv => Ok(()),
    }
}

/// Run `scripts/scrub-azure-userdata.sh`. Located via the
/// `AH_SCRUB_AZURE_USERDATA_SCRIPT` env var first (set by image-build
/// tooling and by the integration tests), then by the canonical
/// install path baked into the base image.
fn run_scrub_azure_userdata() -> Result<()> {
    const DEFAULT_PATH: &str = "/usr/local/lib/agent-harbor/scrub-azure-userdata.sh";
    let script = std::env::var_os("AH_SCRUB_AZURE_USERDATA_SCRIPT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(DEFAULT_PATH));
    if !script.exists() {
        // Not installed (developer machines, non-Linux): silently skip.
        info!(script = %script.display(), "scrub-azure-userdata.sh not present, skipping");
        return Ok(());
    }
    let mut cmd = std::process::Command::new("bash");
    cmd.arg(&script);
    if let Some(endpoint) = std::env::var_os("AH_SCRUB_AZURE_IMDS_ENDPOINT") {
        cmd.arg("--imds-endpoint").arg(endpoint);
    }
    let status = cmd.status().with_context(|| format!("invoke {}", script.display()))?;
    if !status.success() {
        bail!("scrub-azure-userdata.sh exited with status {status}");
    }
    Ok(())
}

/// Unmount the Tart virtio-fs share that carried the bootstrap payload.
/// The mountpoint is the parent of the carrier file (Tart mounts it
/// read-only into the guest at `/Volumes/My Shared Files/ah-bootstrap`).
fn unmount_tart_share(carrier_source: &Path) -> Result<()> {
    let mountpoint = match carrier_source.parent() {
        Some(p) => p.to_path_buf(),
        None => {
            info!(
                source = %carrier_source.display(),
                "tart carrier has no parent dir, skipping unmount"
            );
            return Ok(());
        }
    };
    // macOS uses `diskutil unmount`; Linux uses `umount`. Tart guests
    // are macOS, but we keep the Linux branch so this code also exercises
    // cleanly under integration tests on Linux dev hosts. The cloud-VM
    // bootstrap-leak test sets AH_BOOTSTRAP_TEST_MODE which prevents this
    // function being called in the first place — so what we run here is
    // only ever the production path.
    #[cfg(target_os = "macos")]
    let cmd_name = "diskutil";
    #[cfg(not(target_os = "macos"))]
    let cmd_name = "umount";

    #[cfg(target_os = "macos")]
    let args: Vec<&str> = vec!["unmount", mountpoint.to_str().unwrap_or_default()];
    #[cfg(not(target_os = "macos"))]
    let args: Vec<&str> = vec![mountpoint.to_str().unwrap_or_default()];

    if which::which(cmd_name).is_err() {
        info!(
            cmd = cmd_name,
            "unmount tool not on PATH, skipping share unmount"
        );
        return Ok(());
    }

    let status = std::process::Command::new(cmd_name)
        .args(&args)
        .status()
        .with_context(|| format!("invoke {cmd_name}"))?;
    if !status.success() {
        // Unmount can fail on a one-shot if the kernel still has the
        // file open from the carrier read. Log and move on — the BI3
        // firewall still keeps IMDS sealed even if the share lingers.
        warn!(
            mountpoint = %mountpoint.display(),
            status = ?status,
            "tart share unmount returned non-zero (continuing)"
        );
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Systemd trigger
// ---------------------------------------------------------------------------

#[cfg(target_os = "linux")]
fn trigger_enrollment_daemon(state_dir: &Path) -> Result<()> {
    // SC10: when running inside a container, systemctl is typically
    // either absent or talks to a session bus that doesn't host the
    // unit. Detect the container case (the canonical heuristic is the
    // `/.dockerenv` marker file or a cgroup line containing
    // `docker` / `containerd` / `podman`) and exec the enrollment
    // agent as a child process instead — the bootstrap binary becomes
    // the parent of the enrollment-daemon, which is good enough for
    // single-PID-1 supervisor configurations (tini, dumb-init, or
    // bare bash).
    if is_running_in_container() || which::which("systemctl").is_err() {
        spawn_enrollment_agent_child(state_dir)?;
        return Ok(());
    }

    // We use `systemctl start --no-block` so the bootstrap unit exits
    // promptly. The enrollment-daemon takes over from there.
    let status = std::process::Command::new("systemctl")
        .args(["start", "--no-block", "ah-enrollment-daemon.service"])
        .status()
        .context("invoke systemctl")?;
    if !status.success() {
        bail!("systemctl exited with status {status}");
    }
    Ok(())
}

/// SC10: best-effort container detection for the
/// `trigger_enrollment_daemon` fallback. Returns `true` when either
/// (a) `/.dockerenv` exists, or (b) `/proc/1/cgroup` mentions
/// `docker`, `containerd`, `podman`, or `lxc`. A `false` from this
/// function does NOT prove we're on a real host — it just means the
/// usual heuristics didn't fire; on a non-container Linux the
/// systemctl branch is still the right path.
#[cfg(target_os = "linux")]
fn is_running_in_container() -> bool {
    if Path::new("/.dockerenv").exists() {
        return true;
    }
    if let Ok(contents) = fs::read_to_string("/proc/1/cgroup") {
        for needle in ["docker", "containerd", "podman", "lxc"] {
            if contents.contains(needle) {
                return true;
            }
        }
    }
    false
}

/// SC10: spawn `ah server enrollment-agent` as a detached child. The
/// child inherits stdout/stderr from the bootstrap process so its log
/// output lands on the same stream the container runtime captures.
/// The bootstrap oneshot exits as soon as `spawn` returns; the
/// enrollment-agent then dials the host's fleet QUIC endpoint per its
/// own lifecycle.
#[cfg(target_os = "linux")]
fn spawn_enrollment_agent_child(state_dir: &Path) -> Result<()> {
    let exe = std::env::current_exe().context("locate current ah binary")?;
    let mut cmd = enrollment_agent_child_command(&exe, state_dir);
    // Inherit env so AH_* tracing controls and the standard XDG paths
    // reach the child.
    let _child = cmd.spawn().context("spawn ah server enrollment-agent")?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn enrollment_agent_child_command(exe: &Path, state_dir: &Path) -> std::process::Command {
    let mut cmd = std::process::Command::new(exe);
    cmd.args(["server", "enrollment-agent", "--state-dir"])
        .arg(state_dir)
        .args(["--idle-shutdown", "never"]);
    cmd
}

#[cfg(target_os = "macos")]
fn trigger_enrollment_daemon(_state_dir: &Path) -> Result<()> {
    // On macOS the dev image installs com.agent-harbor.enrollment-daemon
    // as a LaunchDaemon with KeepAlive=true. The daemon already starts
    // automatically at boot, but if it started BEFORE this oneshot
    // managed to write enrollments.toml, its registry will be empty
    // and it won't dial home until something kicks it. `launchctl
    // kickstart -k` stops + restarts the service synchronously; on a
    // KeepAlive daemon it forces a fresh load of the seeded
    // enrollments.toml.
    let status = std::process::Command::new("launchctl")
        .args([
            "kickstart",
            "-k",
            "system/com.agent-harbor.enrollment-daemon",
        ])
        .status()
        .context("invoke launchctl kickstart")?;
    if !status.success() {
        bail!("launchctl kickstart exited with status {status}");
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn trigger_enrollment_daemon(_state_dir: &Path) -> Result<()> {
    // No service manager wired on this platform yet; the daemon is
    // expected to be launched out of band.
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests (unit; integration lives in `tests/server_bootstrap_from_carrier.rs`)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[serial_test::parallel(env)]
    fn carrier_probe_treats_only_not_found_as_absent() {
        let missing = anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::NotFound))
            .context("open optional carrier");
        let inaccessible =
            anyhow::Error::new(std::io::Error::from(std::io::ErrorKind::PermissionDenied))
                .context("open optional carrier");

        assert!(carrier_error_is_not_found(&missing));
        assert!(
            !carrier_error_is_not_found(&inaccessible),
            "permission-denied carriers are present failures, not missing carriers"
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn derive_enrollment_name_hashes_the_full_normalized_url() {
        let production = derive_enrollment_name("https://ap.example.com:4433/prod").unwrap();
        let staging = derive_enrollment_name("https://ap.example.com:4433/staging").unwrap();
        assert!(production.starts_with("bootstrap-"));
        assert_eq!(production.len(), "bootstrap-".len() + 64);
        assert_ne!(production, staging, "paths on one host must not collide");
        assert_eq!(
            production,
            derive_enrollment_name("https://ap.example.com:4433/prod").unwrap()
        );
    }

    #[test]
    #[serial_test::parallel(env)]
    fn derive_enrollment_name_rejects_relative() {
        assert!(derive_enrollment_name("not a url").is_err());
    }

    /// SC10: a base64-encoded `BootstrapPayload` set via
    /// `AH_BOOTSTRAP_PAYLOAD_BASE64` should round-trip through
    /// `decode_env_carrier` + `extract_inner_json` + `serde_json::from_slice`
    /// to the same payload shape the on-disk carriers produce.
    #[test]
    #[serial_test::parallel(env)]
    fn env_carrier_round_trips_canonical_payload() {
        use ah_cloud_bootstrap::{CreatorCredential, EnrollmentDetails, EnrollmentMethod};
        use base64::Engine as _;

        let creator = CreatorCredential {
            ssh_authorized_key: String::new(),
            ssh_from_cidrs: vec![],
            ssh_user: "admin".to_string(),
            purpose: "sc10-env-carrier-test".to_string(),
        };
        let enrollment = EnrollmentDetails {
            server_url: "https://ap.example.com:4111".to_string(),
            fleet_url: Some("https://ap.example.com:4433".to_string()),
            server_spiffe_id: "spiffe://ah.local/ah/serve/test".to_string(),
            server_tls_pin_sha256: String::new(),
            method: EnrollmentMethod::JwtToken,
            token: Some("test-jwt".to_string()),
            token_jti: Some("test-jti".to_string()),
            token_expires_at: None,
            iid_attestor: None,
            feature_set_hint: vec![],
        };
        let payload = ah_cloud_bootstrap::BootstrapPayload::new(
            "dc-session-1",
            "tenant-a",
            "project-x",
            creator,
            enrollment,
        );

        let json = serde_json::to_vec(&payload).expect("serialize payload");
        let b64 = base64::engine::general_purpose::STANDARD.encode(&json);

        let carrier = decode_env_carrier(&b64).expect("decode env carrier");
        assert_eq!(carrier.kind, CarrierKind::ContainerEnv);
        assert_eq!(
            carrier.source,
            PathBuf::from("env://AH_BOOTSTRAP_PAYLOAD_BASE64")
        );

        let inner = extract_inner_json(&carrier).expect("extract inner");
        let decoded: ah_cloud_bootstrap::BootstrapPayload =
            serde_json::from_slice(&inner).expect("parse round-tripped payload");
        assert_eq!(decoded.vm_id, "dc-session-1");
        assert_eq!(decoded.org_id, "tenant-a");
        assert_eq!(decoded.enrollment.token.as_deref(), Some("test-jwt"));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn guess_carrier_kind_handles_known_extensions() {
        assert_eq!(
            guess_carrier_kind(Path::new("/tmp/a.iso")),
            CarrierKind::NoCloudIso
        );
        assert_eq!(
            guess_carrier_kind(Path::new("/tmp/a.json")),
            CarrierKind::TartVirtioFs
        );
        assert_eq!(
            guess_carrier_kind(Path::new("/tmp/a.txt")),
            CarrierKind::CloudInitUserData
        );
    }

    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn transient_handoff_requires_root_owner_and_exact_mode() {
        let path = Path::new("/var/lib/ah/bootstrap.json");
        validate_transient_handoff_metadata(path, 0, 0o600, 1)
            .expect("unaliased root mode 0600 is valid");
        assert!(validate_transient_handoff_metadata(path, 1000, 0o600, 1).is_err());
        assert!(validate_transient_handoff_metadata(path, 0, 0o640, 1).is_err());
        assert!(validate_transient_handoff_metadata(path, 0, 0o400, 1).is_err());
        assert!(validate_transient_handoff_metadata(path, 0, 0o600, 2).is_err());
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[serial_test::parallel(env)]
    fn container_fallback_uses_the_staged_payload_state_directory() {
        use std::os::unix::ffi::OsStrExt as _;

        let command = enrollment_agent_child_command(
            Path::new("/usr/local/bin/ah"),
            Path::new("/custom/enrollment-state"),
        );
        let args: Vec<Vec<u8>> = command.get_args().map(|arg| arg.as_bytes().to_vec()).collect();
        assert_eq!(
            args,
            [
                "server",
                "enrollment-agent",
                "--state-dir",
                "/custom/enrollment-state",
                "--idle-shutdown",
                "never",
            ]
            .map(|arg| arg.as_bytes().to_vec())
        );
    }
}
