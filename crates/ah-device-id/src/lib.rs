// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Stable per-host, per-user **device identity** for fleet membership.
//!
//! Normative source: `specs/Executor-Enrollment.md` §2.4.3 "Device
//! identity". The rules that section imposes, and how this crate satisfies
//! them:
//!
//! | Requirement | How it is met |
//! | --- | --- |
//! | Stable across reboots and daemon restarts | Derived from the OS-managed machine id, which outlives both, never from anything the process generates at startup |
//! | Must not collide between two machines | The machine id is the platform's own unique-per-installation value (`/etc/machine-id`, `IOPlatformUUID`, `MachineGuid`) |
//! | Must not leak a user-identifying value in the clear | The rendered id is a BLAKE3 digest; neither the hostname nor the username is an input, and the machine id and uid that *are* inputs are one-way hashed |
//! | Hosts with no readable machine id still get an id | [`MachineIdSource::Unavailable`] falls back to a random 128-bit id persisted under `$STATE/agent-harbor/device-id`, mode `0600` |
//!
//! The derivation is
//! `blake3(host_machine_id ‖ os_user_id ‖ "agent-harbor/device/v1")`,
//! truncated to 128 bits and rendered as lowercase hex.
//!
//! # Why the id is per-**user** and not merely per-host
//!
//! Two humans signed in to the same shared workstation are two fleet members
//! whose sessions must not be confused, so `os_user_id` is mixed in. On Unix
//! that is the numeric uid (stable across renames, unlike the login name); see
//! [`os_user_id`] for the Windows story.
//!
//! # Device name is *not* an identity
//!
//! [`resolve_device_name`] produces the human-facing label (`ah login list`,
//! the WebUI fleet view, the tray tooltip). §2.4.3 is explicit that it "is
//! never used as an identity" — it is display metadata only, it is
//! user-settable via `ah login --device-name`, and nothing in this module
//! feeds it into [`DeviceId`].
//!
//! # Why this is its own crate
//!
//! It was tempting to make this a module of `ah-domain-types`, which the
//! milestone names first. That crate is a dependency of roughly seventy-five
//! others, and it is deliberately free of platform probing: putting an
//! `ioreg`/registry probe plus `blake3` + `rand_core` + `gethostname` in it
//! would make every one of those crates rebuild whenever the device-identity
//! rules change, for a type that only the enrollment path consumes.
//!
//! # Testability
//!
//! Every environmental input is injectable through
//! [`DeviceIdentity::for_test`], so tests never read `/etc/machine-id`, never
//! shell out to `ioreg`, and never write to the real state directory. The
//! production constructor [`DeviceIdentity::for_host`] is the only path that
//! touches real system locations.

use std::fmt;
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};

use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};

/// Domain-separation suffix from Executor-Enrollment.md §2.4.3. Bound into
/// the hash so a device id can never collide with a digest computed over the
/// same machine id for some other purpose.
pub const DEVICE_ID_DOMAIN: &str = "agent-harbor/device/v1";

/// Truncation width, in bytes, of the BLAKE3 digest (§2.4.3: "truncated to
/// 128 bits").
pub const DEVICE_ID_BYTES: usize = 16;

/// Length of the hex rendering of a [`DeviceId`].
pub const DEVICE_ID_HEX_LEN: usize = DEVICE_ID_BYTES * 2;

/// File name, under the Agent Harbor state directory, of the persisted random
/// fallback id (§2.4.3: "`$STATE/agent-harbor/device-id`").
pub const DEVICE_ID_FALLBACK_FILE: &str = "device-id";

/// Unix mode of the persisted fallback id. The value is a stable identifier
/// for this user's device; other local users have no business reading it.
#[cfg(unix)]
pub const DEVICE_ID_FALLBACK_MODE: u32 = 0o600;

/// Errors produced while deriving or persisting a device id.
#[derive(Debug, thiserror::Error)]
pub enum DeviceIdError {
    /// The rendered form is not `DEVICE_ID_HEX_LEN` lowercase hex characters.
    #[error("not a device id: expected {DEVICE_ID_HEX_LEN} lowercase hex characters, got {0:?}")]
    Malformed(String),

    /// Neither a platform machine id nor a usable state directory was
    /// available, so no id could be produced at all.
    #[error("cannot determine an OS user id for the device-id derivation: {0}")]
    NoOsUserId(String),

    /// Reading or writing the persisted fallback failed.
    #[error("device-id fallback at {path}: {source}")]
    Fallback {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A machine-id source was named explicitly but could not be read.
    #[error("machine-id source {path}: {source}")]
    MachineIdUnreadable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// A device identity: 128 bits rendered as 32 lowercase hex characters.
///
/// Constructed only by [`DeviceIdentity::resolve`] or [`DeviceId::parse`], so
/// an instance is always well-formed.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceId(String);

impl DeviceId {
    /// Derive an id from the two inputs of §2.4.3's formula.
    ///
    /// The three inputs are concatenated with no separator because the formula
    /// in the spec is a plain concatenation, and because on any given host the
    /// platform fixes the machine id's width (32 hex chars on Linux, a
    /// 36-character UUID on macOS and Windows) — the field boundary is
    /// therefore unambiguous for every pair of ids that could ever be
    /// compared, which are ids derived on the *same* platform.
    pub fn derive(host_machine_id: &str, os_user_id: &str) -> Self {
        let mut hasher = blake3::Hasher::new();
        hasher.update(host_machine_id.as_bytes());
        hasher.update(os_user_id.as_bytes());
        hasher.update(DEVICE_ID_DOMAIN.as_bytes());
        let digest = hasher.finalize();
        Self(hex::encode(&digest.as_bytes()[..DEVICE_ID_BYTES]))
    }

    /// Validate an externally supplied rendering (the persisted fallback file,
    /// a value read back off the wire, a config entry).
    pub fn parse(rendered: &str) -> Result<Self, DeviceIdError> {
        let trimmed = rendered.trim();
        let well_formed = trimmed.len() == DEVICE_ID_HEX_LEN
            && trimmed.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
        if !well_formed {
            return Err(DeviceIdError::Malformed(rendered.to_string()));
        }
        Ok(Self(trimmed.to_string()))
    }

    /// Generate a fresh random id. Used only for the §2.4.3 fallback on hosts
    /// with no readable machine id; the result is indistinguishable in shape
    /// from a derived id, so nothing downstream has to special-case it.
    pub fn random() -> Self {
        let mut bytes = [0u8; DEVICE_ID_BYTES];
        OsRng.fill_bytes(&mut bytes);
        Self(hex::encode(bytes))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DeviceId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for DeviceId {
    type Error = DeviceIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<DeviceId> for String {
    fn from(value: DeviceId) -> Self {
        value.0
    }
}

/// Where the host's machine id comes from.
///
/// Splitting this out is what makes the derivation testable: a test injects
/// [`MachineIdSource::File`] pointing at a fixture, or
/// [`MachineIdSource::Unavailable`] to exercise the persisted-random fallback,
/// without the test process ever touching a real system location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineIdSource {
    /// Probe this OS's canonical location (see [`platform_machine_id`]).
    Platform,
    /// Read the id from an explicit file. This is also how the Linux platform
    /// probe is expressed internally (`/etc/machine-id`).
    File(PathBuf),
    /// No platform machine id exists or none is readable; force the §2.4.3
    /// persisted-random fallback.
    Unavailable,
}

/// The environmental inputs of a device-id resolution, bundled so they can be
/// swapped wholesale in tests.
///
/// Mirrors the `AutostartPaths::for_test` precedent in `ah-background`: production
/// code calls [`DeviceIdentity::for_host`], tests call
/// [`DeviceIdentity::for_test`], and both then run the identical
/// [`DeviceIdentity::resolve`] body.
#[derive(Clone, Debug)]
pub struct DeviceIdentity {
    machine_id: MachineIdSource,
    os_user_id: String,
    fallback_path: PathBuf,
}

impl DeviceIdentity {
    /// Production constructor: probe the real platform machine id, the real
    /// OS user id, and point the fallback at
    /// `<state_dir>/device-id`.
    ///
    /// `state_dir` is passed in rather than resolved here so the caller keeps
    /// one state-directory policy (`ah-cli`'s `EnrollmentPaths`, the daemon's
    /// own resolver) instead of this module growing a second one.
    pub fn for_host(state_dir: &Path) -> Result<Self, DeviceIdError> {
        Ok(Self {
            machine_id: MachineIdSource::Platform,
            os_user_id: os_user_id()?,
            fallback_path: state_dir.join(DEVICE_ID_FALLBACK_FILE),
        })
    }

    /// Explicit constructor: every environmental input is supplied by the
    /// caller. [`DeviceIdentity::for_test`] is the name tests use; the
    /// `device_id_probe` helper binary uses this one.
    pub fn new(
        machine_id: MachineIdSource,
        os_user_id: impl Into<String>,
        fallback_path: PathBuf,
    ) -> Self {
        Self {
            machine_id,
            os_user_id: os_user_id.into(),
            fallback_path,
        }
    }

    /// Test constructor: every environmental input is supplied by the caller,
    /// so no test ever reads `/etc/machine-id`, shells out to `ioreg`, or
    /// writes into the real state directory.
    pub fn for_test(
        machine_id: MachineIdSource,
        os_user_id: impl Into<String>,
        fallback_path: PathBuf,
    ) -> Self {
        Self::new(machine_id, os_user_id, fallback_path)
    }

    /// The OS user id this identity derives from.
    pub fn os_user_id(&self) -> &str {
        &self.os_user_id
    }

    /// The path the persisted-random fallback would be written to.
    pub fn fallback_path(&self) -> &Path {
        &self.fallback_path
    }

    /// Resolve the device id.
    ///
    /// Reads the machine id from the configured source and derives
    /// §2.4.3's digest from it. When no machine id is readable, returns the
    /// persisted random id instead, generating and storing it on first use.
    pub fn resolve(&self) -> Result<DeviceId, DeviceIdError> {
        match self.read_machine_id()? {
            Some(machine_id) => Ok(DeviceId::derive(&machine_id, &self.os_user_id)),
            None => persisted_fallback_id(&self.fallback_path),
        }
    }

    /// Read the machine id from the configured source.
    ///
    /// `Ok(None)` means "this host has no readable machine id" — the signal
    /// that selects the fallback. An explicitly named
    /// [`MachineIdSource::File`] that exists but cannot be read is an error
    /// rather than a silent fallback: a caller that named a file meant it.
    fn read_machine_id(&self) -> Result<Option<String>, DeviceIdError> {
        match &self.machine_id {
            MachineIdSource::Platform => Ok(platform_machine_id()),
            MachineIdSource::File(path) => match fs::read_to_string(path) {
                Ok(contents) => Ok(non_empty(contents.trim())),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(source) => Err(DeviceIdError::MachineIdUnreadable {
                    path: path.clone(),
                    source,
                }),
            },
            MachineIdSource::Unavailable => Ok(None),
        }
    }
}

fn non_empty(value: &str) -> Option<String> {
    if value.is_empty() {
        None
    } else {
        Some(value.to_string())
    }
}

/// Read, or generate-and-persist, the random fallback id.
///
/// §2.4.3: "A host with no readable machine id falls back to a random id
/// persisted under `$STATE/agent-harbor/device-id`, which is stable for as
/// long as that state directory survives." The persisted value *is* the
/// device id — the file is named `device-id`, not `machine-id` — so a second
/// call returns it verbatim without re-hashing.
///
/// A corrupt or truncated file is treated as absent and rewritten: a host that
/// lost its fallback id is better served by a fresh stable one than by a hard
/// failure on every daemon start.
pub fn persisted_fallback_id(path: &Path) -> Result<DeviceId, DeviceIdError> {
    match fs::read_to_string(path) {
        Ok(contents) => {
            if let Ok(existing) = DeviceId::parse(&contents) {
                return Ok(existing);
            }
            tracing::warn!(
                path = %path.display(),
                "device-id fallback file is malformed; regenerating"
            );
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(DeviceIdError::Fallback {
                path: path.to_path_buf(),
                source,
            });
        }
    }

    let generated = DeviceId::random();
    write_fallback_id(path, &generated)?;
    Ok(generated)
}

/// Write the fallback id atomically at mode `0600`.
///
/// The temp-file + rename dance keeps a concurrent reader (a second `ah`
/// process racing the daemon on first run) from ever observing a partial id,
/// and the mode is applied to the temp file *before* the rename so the private
/// bits are in place the instant the name becomes visible.
fn write_fallback_id(path: &Path, id: &DeviceId) -> Result<(), DeviceIdError> {
    let io_err = |source: std::io::Error| DeviceIdError::Fallback {
        path: path.to_path_buf(),
        source,
    };

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(io_err)?;
    }

    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".tmp.{}", std::process::id()));
    let tmp = PathBuf::from(tmp);

    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(DEVICE_ID_FALLBACK_MODE);
    }

    {
        let mut file = options.open(&tmp).map_err(io_err)?;
        file.write_all(id.as_str().as_bytes()).map_err(io_err)?;
        file.write_all(b"\n").map_err(io_err)?;
        file.sync_all().map_err(io_err)?;
    }

    // `OpenOptions::mode` only applies to files this call *created*; a leftover
    // temp file from a crashed run would keep its old mode, so re-assert it.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp, fs::Permissions::from_mode(DEVICE_ID_FALLBACK_MODE))
            .map_err(io_err)?;
    }

    fs::rename(&tmp, path).map_err(io_err)
}

/// Probe the platform's canonical machine id, or `None` when it is missing or
/// unreadable (the §2.4.3 fallback trigger).
///
/// - **Linux**: `/etc/machine-id`, falling back to `/var/lib/dbus/machine-id`
///   for hosts where systemd's copy was never created. Format:
///   <https://www.freedesktop.org/software/systemd/man/latest/machine-id.html>
/// - **macOS**: `IOPlatformUUID` of the `IOPlatformExpertDevice` node, read via
///   `ioreg`. See
///   <https://developer.apple.com/documentation/iokit/iokit_fundamentals>
///   (the same value `system_profiler SPHardwareDataType` reports as
///   "Hardware UUID").
/// - **Windows**: `HKLM\SOFTWARE\Microsoft\Cryptography\MachineGuid`, written
///   once at install time. See
///   <https://learn.microsoft.com/en-us/windows/win32/seccng/cng-features>.
pub fn platform_machine_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
            if let Ok(contents) = fs::read_to_string(path) {
                if let Some(id) = non_empty(contents.trim()) {
                    return Some(id);
                }
            }
        }
        None
    }

    #[cfg(target_os = "macos")]
    {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("/usr/sbin/ioreg")
            .args(["-rd1", "-c", "IOPlatformExpertDevice"])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_ioreg_platform_uuid(&String::from_utf8_lossy(&output.stdout))
    }

    #[cfg(target_os = "windows")]
    {
        use ah_process_output::ReliableOutput;
        let output = std::process::Command::new("reg")
            .args([
                "query",
                r"HKLM\SOFTWARE\Microsoft\Cryptography",
                "/v",
                "MachineGuid",
            ])
            .reliable_output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        parse_reg_machine_guid(&String::from_utf8_lossy(&output.stdout))
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

/// Extract `IOPlatformUUID` from `ioreg -rd1 -c IOPlatformExpertDevice`
/// output, whose relevant line looks like:
/// `    "IOPlatformUUID" = "3F1E0C1A-...-9B2D"`.
///
/// Compiled on every platform (not just macOS) so the parser stays covered by
/// the unit tests below wherever the suite runs.
pub fn parse_ioreg_platform_uuid(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let Some(rest) = line.split_once("\"IOPlatformUUID\"").map(|(_, rest)| rest) else {
            continue;
        };
        let Some(rest) = rest.split_once('=').map(|(_, rest)| rest) else {
            continue;
        };
        let value = rest.trim().trim_matches('"').trim();
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// Extract `MachineGuid` from `reg query` output, whose relevant line looks
/// like: `    MachineGuid    REG_SZ    3f1e0c1a-...-9b2d`.
///
/// Compiled on every platform so the parser stays covered by the unit tests
/// below wherever the suite runs.
pub fn parse_reg_machine_guid(stdout: &str) -> Option<String> {
    for line in stdout.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() != Some("MachineGuid") {
            continue;
        }
        // Skip the type column (`REG_SZ`) and take the value.
        let _ty = fields.next()?;
        let value = fields.next()?;
        if !value.is_empty() {
            return Some(value.to_string());
        }
    }
    None
}

/// The OS-level identity of the calling user.
///
/// On Unix this is the numeric uid: unlike the login name it survives a
/// `usermod -l` rename, and unlike `$USER` it cannot be spoofed by the
/// environment. On Windows there is no uid, so `%USERNAME%` is used; the
/// value only has to be stable and locally unique, and it is hashed before it
/// ever leaves the host.
pub fn os_user_id() -> Result<String, DeviceIdError> {
    #[cfg(unix)]
    {
        // SAFETY: `getuid` takes no arguments, cannot fail, and has no
        // preconditions (POSIX.1-2008).
        Ok(unsafe { libc::getuid() }.to_string())
    }

    #[cfg(not(unix))]
    {
        std::env::var("USERNAME")
            .ok()
            .filter(|name| !name.is_empty())
            .ok_or_else(|| DeviceIdError::NoOsUserId("%USERNAME% is unset or empty".to_string()))
    }
}

/// The human-facing device name (§2.4.3).
///
/// This is **display metadata**: `ah login list`, the WebUI fleet view and the
/// tray tooltip render it, and nothing derives identity from it. An explicit
/// `ah login --device-name` wins; otherwise the hostname is used; if even that
/// is unavailable the caller gets a neutral placeholder rather than an error,
/// because a missing label must never fail a login.
pub fn resolve_device_name(override_name: Option<&str>) -> String {
    if let Some(name) = override_name.map(str::trim).filter(|name| !name.is_empty()) {
        return name.to_string();
    }
    default_device_name()
}

/// Placeholder used when the host refuses to report a hostname.
pub const UNKNOWN_DEVICE_NAME: &str = "unknown-device";

/// The environment variable that names this machine in place of its host
/// name: for a host whose name says nothing (a container's random one) and
/// for tests, which must not depend on the build machine's name. Honoured
/// wherever the device name is the default ([`default_device_name`]): the
/// device name a login enrolls and the host a direct session's registration
/// names (`specs/REST-Service/API.md` `PUT /api/v1/sessions/{id}/direct`).
pub const DEVICE_NAME_ENV: &str = "AH_DEVICE_NAME";

/// The name this machine reports for itself: [`DEVICE_NAME_ENV`] when set,
/// else its host name; `None` when neither names it.
pub fn reported_device_name() -> Option<String> {
    std::env::var(DEVICE_NAME_ENV)
        .ok()
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .or_else(|| {
            gethostname::gethostname()
                .to_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
        })
}

/// The default human-facing device name: [`reported_device_name`], or
/// [`UNKNOWN_DEVICE_NAME`] when the machine reports none.
pub fn default_device_name() -> String {
    reported_device_name().unwrap_or_else(|| UNKNOWN_DEVICE_NAME.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every test in this module writes its full narrative here; on success
    /// nothing is echoed to the console (AGENTS.md test-output convention),
    /// and on panic the path + size are printed so the log can be opened
    /// directly.
    struct TestLog {
        path: PathBuf,
        file: fs::File,
    }

    impl TestLog {
        fn new(name: &str) -> Self {
            let stamp = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time")
                .as_nanos();
            let dir = PathBuf::from("target/test-logs/ah-device-id");
            fs::create_dir_all(&dir).expect("create device-id test log dir");
            let path = dir.join(format!("{name}-{}-{stamp}.log", std::process::id()));
            let mut file = fs::File::create(&path).expect("create device-id test log");
            writeln!(file, "test={name}").expect("write device-id test log header");
            Self { path, file }
        }

        fn record(&mut self, message: impl AsRef<str>) {
            writeln!(self.file, "{}", message.as_ref()).expect("write device-id test log");
        }
    }

    impl Drop for TestLog {
        fn drop(&mut self) {
            if std::thread::panicking() {
                let _ = self.file.flush();
                let size = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
                let _ = writeln!(
                    std::io::stderr(),
                    "test log available at {} ({} bytes)",
                    self.path.display(),
                    size
                );
            }
        }
    }

    #[test]
    fn derive_is_pure_and_domain_separated() {
        let mut log = TestLog::new("derive_is_pure_and_domain_separated");
        let a = DeviceId::derive("machine-a", "1000");
        let b = DeviceId::derive("machine-a", "1000");
        log.record(format!("a={a} b={b}"));
        assert_eq!(a, b, "the derivation must be a pure function of its inputs");
        assert_eq!(a.as_str().len(), DEVICE_ID_HEX_LEN);

        // The domain string is the third input, so a hash of the two fields
        // alone must not equal the device id.
        let mut undomained = blake3::Hasher::new();
        undomained.update(b"machine-a");
        undomained.update(b"1000");
        let undomained = hex::encode(&undomained.finalize().as_bytes()[..DEVICE_ID_BYTES]);
        log.record(format!("undomained={undomained}"));
        assert_ne!(
            a.as_str(),
            undomained,
            "the '{DEVICE_ID_DOMAIN}' domain string must be bound into the digest"
        );
    }

    #[test]
    fn parse_rejects_malformed_renderings() {
        let mut log = TestLog::new("parse_rejects_malformed_renderings");
        for bad in [
            "",
            "xyz",
            "ABCDEF0123456789ABCDEF0123456789", // uppercase is not the canonical form
            "abcdef0123456789abcdef012345678",  // one short
            "abcdef0123456789abcdef0123456789a", // one long
        ] {
            log.record(format!("rejecting {bad:?}"));
            assert!(
                DeviceId::parse(bad).is_err(),
                "{bad:?} must not parse as a device id"
            );
        }
        let good = DeviceId::derive("m", "u");
        assert_eq!(DeviceId::parse(good.as_str()).unwrap(), good);
        // A trailing newline is what the persisted fallback file carries.
        assert_eq!(
            DeviceId::parse(&format!("{good}\n")).unwrap(),
            good,
            "the persisted form ends in a newline and must still parse"
        );
    }

    #[test]
    fn ioreg_output_is_parsed() {
        let mut log = TestLog::new("ioreg_output_is_parsed");
        // Trimmed but otherwise verbatim `ioreg -rd1 -c IOPlatformExpertDevice`.
        let stdout = r#"
+-o J316sAP  <class IOPlatformExpertDevice, id 0x100000253, registered>
    {
      "IOPolledInterface" = "AppleARMWatchdogTimerHibernateHandler is not serializable"
      "IOPlatformUUID" = "3F1E0C1A-7B4D-5A6E-8C9F-0A1B2C3D4E5F"
      "IOPlatformSerialNumber" = "C02ABCDEFGH"
    }
"#;
        let parsed = parse_ioreg_platform_uuid(stdout);
        log.record(format!("parsed={parsed:?}"));
        assert_eq!(
            parsed.as_deref(),
            Some("3F1E0C1A-7B4D-5A6E-8C9F-0A1B2C3D4E5F")
        );
        assert_eq!(parse_ioreg_platform_uuid("no uuid here"), None);
    }

    #[test]
    fn reg_query_output_is_parsed() {
        let mut log = TestLog::new("reg_query_output_is_parsed");
        let stdout = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Cryptography\r\n    MachineGuid    REG_SZ    3f1e0c1a-7b4d-5a6e-8c9f-0a1b2c3d4e5f\r\n\r\n";
        let parsed = parse_reg_machine_guid(stdout);
        log.record(format!("parsed={parsed:?}"));
        assert_eq!(
            parsed.as_deref(),
            Some("3f1e0c1a-7b4d-5a6e-8c9f-0a1b2c3d4e5f")
        );
        assert_eq!(parse_reg_machine_guid("no guid here"), None);
    }

    #[test]
    fn device_name_defaults_to_hostname_and_is_overridable() {
        let mut log = TestLog::new("device_name_defaults_to_hostname_and_is_overridable");
        let hostname = default_device_name();
        log.record(format!("hostname={hostname}"));
        assert!(!hostname.is_empty());
        assert_eq!(resolve_device_name(None), hostname);
        // Blank/whitespace overrides are not names; they fall back.
        assert_eq!(resolve_device_name(Some("   ")), hostname);
        assert_eq!(
            resolve_device_name(Some("  Sunset Ridge Laptop ")),
            "Sunset Ridge Laptop"
        );
    }

    /// The device *name* is display metadata (§2.4.3 "never used as an
    /// identity"). Changing it must not perturb the id.
    #[test]
    fn device_name_never_feeds_the_identity() {
        let mut log = TestLog::new("device_name_never_feeds_the_identity");
        let dir = tempfile::tempdir().expect("tempdir");
        let machine_id = dir.path().join("machine-id");
        fs::write(&machine_id, "0123456789abcdef0123456789abcdef").expect("write machine id");

        let identity = DeviceIdentity::for_test(
            MachineIdSource::File(machine_id),
            "1000",
            dir.path().join("device-id"),
        );
        let before = identity.resolve().expect("resolve");
        let named = resolve_device_name(Some("a completely different label"));
        let after = identity.resolve().expect("resolve");
        log.record(format!("before={before} after={after} name={named}"));
        assert_eq!(before, after);
    }
}
