// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! `ah server bootstrap-from-carrier` — Phase-1 oneshot service.
//!
//! This subcommand is **not user-facing**. It is the `ExecStart` of the
//! `ah-bootstrap.service` systemd unit (and of the equivalent macOS
//! `LaunchDaemon`). It implements the first-boot lifecycle from
//! `specs/Public/Cloud-VM-Bootstrap-Wire.md §§4,9`:
//!
//! 1. Locate the bootstrap payload by scanning the canonical in-guest
//!    read paths in order (cloud-init NoCloud user-data, QEMU `fw_cfg`
//!    sysfs, Tart virtio-fs share, Windows `ProgramData`).
//! 2. Parse the payload, validate `schema_version == 1`.
//! 3. Write the canonical bootstrap to `/var/lib/ah/bootstrap.json`
//!    with mode `0600` (owner `ah-enroll` in production; the calling
//!    UID in test mode).
//! 4. Append the creator's break-glass SSH key to
//!    `~<ssh_user>/.ssh/authorized_keys`.
//! 5. Seed an entry into the daemon's `enrollments.toml`, keyed by the
//!    enrollment server's hostname, with `bootstrap_source` pointing at
//!    the canonical `bootstrap.json`.
//! 6. Scrub the carrier source (best-effort delete; full IMDS-leak
//!    guards land in BI3).
//! 7. Trigger `ah-enrollment-daemon.service` (also best-effort —
//!    systemd ordering already brings the daemon up via `Wants=`).
//!
//! The script is **idempotent**: if `/var/lib/ah/bootstrap.json`
//! already exists from a prior boot or from cloud-init `write_files`,
//! the script logs `"already provisioned"`, parses the canonical
//! payload, and ensures the enrollment registry is seeded without
//! touching the original carrier. Boot-restart and snapshot-resume are
//! not re-enrollment events.

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use tracing::{info, warn};
use url::Url;

use ah_cloud_bootstrap::{
    BootstrapPayload, SCHEMA_VERSION, fetch_bootstrap_payload, nocloud, parse_second_stage,
};
use ah_enroll_config::{
    EnrollmentEntry, EnrollmentRegistry, EnrollmentState, IdentityProviderKind,
};

/// Default install target for the canonical payload (Linux/macOS).
pub const DEFAULT_BOOTSTRAP_JSON_PATH: &str = "/var/lib/ah/bootstrap.json";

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
    /// Override the on-disk install path for the canonical bootstrap
    /// (default `/var/lib/ah/bootstrap.json`). Used by tests so each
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

    /// Skip the `chown ah-enroll:ah-enroll` step on the canonical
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

fn run_bootstrap(targets: BootstrapTargets) -> Result<()> {
    // ---- Idempotency / cloud-init direct-carrier gate.
    //
    // QEMU/NoCloud user-data writes the canonical file directly via
    // cloud-init `write_files`. That file existing therefore does NOT
    // prove the registry has already been seeded; it only proves the
    // payload was delivered. Treat the canonical file as another
    // carrier, but do not touch or scrub any original carrier path.
    if targets.bootstrap_json.exists() {
        let payload = parse_canonical_payload(&targets.bootstrap_json)?;
        validate_schema_version(&payload)?;
        seed_enrollment_if_needed(&targets, &payload)?;
        trigger_daemon_if_needed(targets.test_mode);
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
    let found = match locate_carrier()? {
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

    // ---- Write `/var/lib/ah/bootstrap.json` with mode 0600.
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
    trigger_daemon_if_needed(targets.test_mode);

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

fn parse_canonical_payload(path: &Path) -> Result<BootstrapPayload> {
    let bytes = fs::read(path).with_context(|| format!("read canonical {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse canonical {}", path.display()))
}

fn seed_enrollment_if_needed(targets: &BootstrapTargets, payload: &BootstrapPayload) -> Result<()> {
    // `changed` is only consulted on unix (chown-after-write). Bind it on unix,
    // discard the return on Windows.
    #[cfg(unix)]
    let changed = seed_enrollment(&targets.enrollments_toml, &targets.bootstrap_json, payload)
        .context("seed enrollments.toml")?;
    #[cfg(not(unix))]
    let _ = seed_enrollment(&targets.enrollments_toml, &targets.bootstrap_json, payload)
        .context("seed enrollments.toml")?;

    // Chown enrollments.toml to ah-enroll:ah-enroll-admin so the
    // daemon (running as ah-enroll) can reapply M11 §2.3.1 perms on
    // startup. seed_enrollment writes the file via save_atomic which
    // leaves it owned by the bootstrap caller (root). Without this
    // chown the daemon's chmod call fails EPERM. Re-apply even when
    // the entry was already current; a cloud-init direct carrier may
    // be recovering from an earlier partial bootstrap.
    #[cfg(unix)]
    if !targets.test_mode && (changed || targets.enrollments_toml.exists()) {
        if let Err(err) = chown_enrollments_toml(&targets.enrollments_toml) {
            warn!(error = %err, "chown enrollments.toml failed (continuing)");
        }
    }

    Ok(())
}

fn trigger_daemon_if_needed(test_mode: bool) {
    if !test_mode {
        if let Err(err) = trigger_enrollment_daemon() {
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

fn locate_carrier() -> Result<Option<FoundCarrier>> {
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
        if p.exists() {
            return Ok(Some(read_carrier(&p, CarrierKind::CloudInitUserData)?));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_FW_CFG") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(Some(read_carrier(&p, CarrierKind::FwCfgRaw)?));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_TART") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(Some(read_carrier(&p, CarrierKind::TartVirtioFs)?));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_NOCLOUD_ISO") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(Some(read_carrier(&p, CarrierKind::NoCloudIso)?));
        }
    }
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_WINDOWS") {
        let p = PathBuf::from(path);
        if p.exists() {
            return Ok(Some(read_carrier(&p, CarrierKind::WindowsProgramData)?));
        }
    }
    // Generic "any path" override for non-Windows tests that don't want
    // to think about which carrier kind they're using.
    if let Some(path) = std::env::var_os("AH_BOOTSTRAP_CARRIER_PATH") {
        let p = PathBuf::from(path);
        if p.exists() {
            // Best-guess: dispatch by extension. `.iso` → NoCloud ISO;
            // `.json` → plain JSON; otherwise treat as cloud-init YAML.
            let kind = guess_carrier_kind(&p);
            return Ok(Some(read_carrier(&p, kind)?));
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
        let carrier = read_carrier(&ci, CarrierKind::CloudInitUserData)?;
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
    if fw.exists() {
        return Ok(Some(read_carrier(fw, CarrierKind::FwCfgRaw)?));
    }
    let tart = Path::new(CARRIER_TART_SHARE);
    if tart.exists() {
        return Ok(Some(read_carrier(tart, CarrierKind::TartVirtioFs)?));
    }
    let win = Path::new(CARRIER_WINDOWS);
    if win.exists() {
        return Ok(Some(read_carrier(win, CarrierKind::WindowsProgramData)?));
    }
    Ok(None)
}

fn guess_carrier_kind(path: &Path) -> CarrierKind {
    match path.extension().and_then(|s| s.to_str()) {
        Some("iso") => CarrierKind::NoCloudIso,
        Some("json") => CarrierKind::TartVirtioFs,
        _ => CarrierKind::CloudInitUserData,
    }
}

fn read_carrier(path: &Path, kind: CarrierKind) -> Result<FoundCarrier> {
    let bytes = fs::read(path).with_context(|| format!("read carrier {}", path.display()))?;
    Ok(FoundCarrier {
        source: path.to_path_buf(),
        kind,
        bytes,
    })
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
    if !root.exists() {
        return Ok(Vec::new());
    }
    let mut candidates: Vec<PathBuf> = Vec::new();
    for entry in
        fs::read_dir(root).with_context(|| format!("scan cloud-init root {}", root.display()))?
    {
        let entry = entry?;
        let user_data = entry.path().join("user-data.txt");
        if user_data.is_file() {
            candidates.push(user_data);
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
        CarrierKind::TartVirtioFs | CarrierKind::WindowsProgramData | CarrierKind::ContainerEnv => {
            Ok(found.bytes.clone())
        }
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

    // Write to <path>.tmp, fsync, rename — atomic swap.
    let mut tmp = bootstrap_json.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)
            .with_context(|| format!("open {}", tmp.display()))?;
        file.write_all(&bytes).with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all().with_context(|| format!("fsync {}", tmp.display()))?;
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", tmp.display()))?;
        if !test_mode {
            // Production: chown ah-enroll:ah-enroll so the daemon can
            // read it without elevated privileges. We resolve the UID
            // via the system password database; if the user is
            // missing we fail loudly — the postinstall script is
            // responsible for creating it.
            chown_to_ah_enroll(&tmp)?;
        }
    }
    #[cfg(not(unix))]
    let _ = test_mode;

    fs::rename(&tmp, bootstrap_json)
        .with_context(|| format!("rename to {}", bootstrap_json.display()))?;
    Ok(())
}

#[cfg(unix)]
fn chown_to_ah_enroll(path: &Path) -> Result<()> {
    use nix::unistd::{Gid, Uid, chown};
    let user_uid = lookup_uid("ah-enroll")
        .context("lookup ah-enroll UID (run the postinstall script first?)")?;
    let user_gid = lookup_gid("ah-enroll").context("lookup ah-enroll GID")?;
    chown(
        path,
        Some(Uid::from_raw(user_uid)),
        Some(Gid::from_raw(user_gid)),
    )
    .with_context(|| format!("chown ah-enroll:ah-enroll {}", path.display()))?;
    Ok(())
}

#[cfg(unix)]
fn chown_enrollments_toml(path: &Path) -> Result<()> {
    use nix::unistd::{Gid, Uid, chown};
    let user_uid = lookup_uid("ah-enroll")
        .context("lookup ah-enroll UID (run the postinstall script first?)")?;
    let group_gid = lookup_gid("ah-enroll-admin")
        .context("lookup ah-enroll-admin GID (run the postinstall script first?)")?;
    chown(
        path,
        Some(Uid::from_raw(user_uid)),
        Some(Gid::from_raw(group_gid)),
    )
    .with_context(|| format!("chown ah-enroll:ah-enroll-admin {}", path.display()))?;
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
    fs::create_dir_all(&ssh_dir).with_context(|| format!("create {}", ssh_dir.display()))?;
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

    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .open(&auth_keys)
        .with_context(|| format!("open {}", auth_keys.display()))?;
    file.write_all(line.as_bytes())
        .with_context(|| format!("write {}", auth_keys.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&auth_keys, fs::Permissions::from_mode(0o600))
            .with_context(|| format!("chmod 0600 {}", auth_keys.display()))?;
    }
    Ok(())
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
/// `EnrollmentDetails`) or the hostname of `enrollment.server_url`. The
/// `bootstrap_source` field points at the canonical payload so the
/// daemon knows to redeem it on the first SVID-fetch attempt.
fn seed_enrollment(
    enrollments_toml: &Path,
    bootstrap_json: &Path,
    payload: &BootstrapPayload,
) -> Result<bool> {
    let name = derive_enrollment_name(&payload.enrollment.server_url)?;
    let mut registry = EnrollmentRegistry::load_or_default(enrollments_toml)
        .with_context(|| format!("load {}", enrollments_toml.display()))?;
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
    registry
        .save_atomic(enrollments_toml)
        .with_context(|| format!("save {}", enrollments_toml.display()))?;
    Ok(true)
}

/// Hostname of the server URL, or the URL itself if it does not parse.
/// Empty hostnames fall back to `"default"`.
fn derive_enrollment_name(server_url: &str) -> Result<String> {
    let url = Url::parse(server_url)
        .with_context(|| format!("parse enrollment server_url {server_url}"))?;
    let host = url
        .host_str()
        .ok_or_else(|| anyhow!("enrollment server_url {server_url} has no host"))?;
    Ok(host.to_string())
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
        CarrierKind::CloudInitUserData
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
        CarrierKind::FwCfgRaw | CarrierKind::WindowsProgramData => Ok(()),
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
fn trigger_enrollment_daemon() -> Result<()> {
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
        spawn_enrollment_agent_child()?;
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
fn spawn_enrollment_agent_child() -> Result<()> {
    let exe = std::env::current_exe().context("locate current ah binary")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("server").arg("enrollment-agent");
    // Inherit env so AH_* tracing controls and the standard XDG paths
    // reach the child.
    let _child = cmd.spawn().context("spawn ah server enrollment-agent")?;
    Ok(())
}

#[cfg(target_os = "macos")]
fn trigger_enrollment_daemon() -> Result<()> {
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
fn trigger_enrollment_daemon() -> Result<()> {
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
    fn derive_enrollment_name_uses_host() {
        assert_eq!(
            derive_enrollment_name("https://ap.example.com:4433").unwrap(),
            "ap.example.com"
        );
    }

    #[test]
    fn derive_enrollment_name_rejects_relative() {
        assert!(derive_enrollment_name("not a url").is_err());
    }

    /// SC10: a base64-encoded `BootstrapPayload` set via
    /// `AH_BOOTSTRAP_PAYLOAD_BASE64` should round-trip through
    /// `decode_env_carrier` + `extract_inner_json` + `serde_json::from_slice`
    /// to the same payload shape the on-disk carriers produce.
    #[test]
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
        assert_eq!(decoded.tenant_id, "tenant-a");
        assert_eq!(decoded.enrollment.token.as_deref(), Some("test-jwt"));
    }

    #[test]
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
}
