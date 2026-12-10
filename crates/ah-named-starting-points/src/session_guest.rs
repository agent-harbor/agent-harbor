// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore fT

//! Turning a plain Ubuntu machine into an Agent Harbor session guest over a
//! [`TargetChannel`] (CVA-AREQ3; `specs/Cloud-VM-Adapters.md` § "Running a
//! session on a plain base instance").
//!
//! A plain base image runs no enrollment agent. Over the launcher's channel
//! (a shell as the machine's administrator and a file copy), these steps
//! give it what the session base image has, and then the session's
//! enrollment payload, so that from enrollment on the session runs exactly
//! as on a session image:
//!
//! 1. [`provision_session_guest`] copies the static Linux `ah` the host
//!    gives plain instances ([`SessionGuestBinary`], the `[cloud.aws]
//!    plain-base-ah-binary` setting), checks its SHA-256 on the executor and
//!    on the machine, and runs the session base image template's own
//!    provisioning steps as root: `infra/packer/scripts/install-ah.sh` with
//!    `AH_BINARY`, then
//!    `packaging/sc27-base-images/ubuntu/install-ah-session-services.sh`,
//!    which create the [`SESSION_GUEST_ACCOUNT`] account, the sudoers bridge
//!    and the bootstrap and enrollment units. The scripts and unit files are
//!    the repository's, compiled into this crate, so a launcher cannot drift
//!    from the image template (`infra/packer/aws-session-base.pkr.hcl`).
//! 2. A starting-point bundle, when the session has one, is delivered next
//!    by the caller ([`crate::delivery::deliver`], with
//!    [`SESSION_GUEST_ACCOUNT`] as the session account).
//! 3. [`hand_over_bootstrap`] writes the BI1 payload to the canonical
//!    transient handoff, `/var/lib/ah/bootstrap.json`
//!    ([`GUEST_BOOTSTRAP_JSON_PATH`]), `root:root`, mode `0600`, one link
//!    (`specs/Cloud-VM-Bootstrap-Wire.md` §4 step 5), its bytes on the
//!    channel's standard input and never on a command line, and starts
//!    [`BOOTSTRAP_UNIT`], which stages it, deletes the handoff and starts
//!    the enrollment agent.
//! 4. [`revoke_authorized_key`] removes the launcher's key from the
//!    administrator's `authorized_keys`: the session needs no SSH after the
//!    handover.
//!
//! No credential travels on the channel: the session's provider key reaches
//! the enrolled guest in `ExecuteAgent`'s scoped `credential_env` over its
//! QUIC connection (CVA-AREQ2). The channel carries the binary, the
//! provisioning files, the bundle and the single-use enrollment payload.

use crate::delivery::{DeliveryError, TargetChannel, remote_sha256, shell_quote};
use ah_cloud_bootstrap::{BootstrapPayload, GUEST_BOOTSTRAP_JSON_PATH};
use std::path::{Path, PathBuf};

/// The setting that names the static Linux `ah` given to plain instances.
pub const PLAIN_BASE_AH_BINARY_SETTING: &str = "[cloud.aws] plain-base-ah-binary";

/// The account the enrolled agent runs sessions as, which
/// `install-ah-session-services.sh` creates; a bundle delivered to a session
/// guest is restored as it.
pub const SESSION_GUEST_ACCOUNT: &str = "agent";

/// The first-boot oneshot that stages the handoff and starts the enrollment
/// agent.
pub const BOOTSTRAP_UNIT: &str = "ah-bootstrap-from-carrier.service";

/// Where the provisioning files and the binary are staged on the machine
/// (root-only, removed afterwards).
pub const DEFAULT_PROVISIONING_STAGING: &str = "/var/tmp/ah-session-guest";

/// The handoff is written here first, in the same directory, so the
/// canonical path appears only once it is `root:root` `0600` with one link.
const HANDOFF_TEMP: &str = "/var/lib/ah/.bootstrap.json.handoff";

/// One file of the session base image template's provisioning.
struct ProvisioningFile {
    name: &'static str,
    contents: &'static [u8],
}

/// The template's provisioning files (`infra/packer/aws-session-base.pkr.hcl`
/// uploads the same ones), compiled in so the launcher runs exactly what the
/// image build runs.
const PROVISIONING_FILES: [ProvisioningFile; 6] = [
    ProvisioningFile {
        name: "install-ah.sh",
        contents: include_bytes!("../../../infra/packer/scripts/install-ah.sh"),
    },
    ProvisioningFile {
        name: "install-ah-session-services.sh",
        contents: include_bytes!(
            "../../../packaging/sc27-base-images/ubuntu/install-ah-session-services.sh"
        ),
    },
    ProvisioningFile {
        name: "ah-server-enrollment-agent.service",
        contents: include_bytes!(
            "../../../packaging/sc27-base-images/ubuntu/ah-server-enrollment-agent.service"
        ),
    },
    ProvisioningFile {
        name: "ah-bootstrap-from-carrier.service",
        contents: include_bytes!(
            "../../../packaging/sc27-base-images/ubuntu/ah-bootstrap-from-carrier.service"
        ),
    },
    // The IMDS firewall: a plain cloud instance has the metadata service, so
    // it gets the same guard, and the enrollment agent the same readiness
    // gate, as the image (install-ah-session-services.sh refuses to run
    // without them).
    ProvisioningFile {
        name: "install-imds-firewall.sh",
        contents: include_bytes!(
            "../../../packaging/sc27-base-images/ubuntu/install-imds-firewall.sh"
        ),
    },
    ProvisioningFile {
        name: "ah-imds-firewall.service",
        contents: include_bytes!(
            "../../../packaging/sc27-base-images/ubuntu/ah-imds-firewall.service"
        ),
    },
];

/// Why turning a plain machine into a session guest failed.
#[derive(Debug, thiserror::Error)]
pub enum SessionGuestError {
    /// No `ah` is configured for plain instances.
    #[error(
        "a session on the plain base image needs the static Linux `ah` it installs: \
         {PLAIN_BASE_AH_BINARY_SETTING} is not set"
    )]
    NoAhBinary,
    /// The configured `ah` cannot be used.
    #[error("{PLAIN_BASE_AH_BINARY_SETTING} = {path}: {reason}")]
    AhBinary {
        /// The configured path.
        path: PathBuf,
        /// Why.
        reason: String,
    },
    /// The copy on the machine, or the executor's file at copy time, is not
    /// the binary that was checked before the launch.
    ///
    /// Boxed (`clippy::result_large_err`): this is the enum's largest
    /// variant, and `SessionGuestError` is the `Err` of many functions.
    #[error(
        "the `ah` copied to {target} does not match {path} as checked before the launch \
         ({expected}): the copy on {target} is {remote}, the executor's file is now {local}",
        target = details.target,
        path = details.path.display(),
        expected = details.expected,
        remote = details.remote,
        local = details.local,
    )]
    ChecksumMismatch {
        /// The mismatch details.
        details: Box<ChecksumMismatchDetails>,
    },
    /// A step on the machine failed.
    #[error("{step} failed on {target} (exit {status}): {output}")]
    StepFailed {
        /// The target.
        target: String,
        /// What was being done.
        step: &'static str,
        /// Its exit status.
        status: i32,
        /// The tail of its output.
        output: String,
    },
    /// The channel failed.
    #[error(transparent)]
    Channel(#[from] DeliveryError),
}

/// [`SessionGuestError::ChecksumMismatch`]'s fields, boxed out of the enum.
#[derive(Debug)]
pub struct ChecksumMismatchDetails {
    /// The target.
    pub target: String,
    /// The configured path.
    pub path: PathBuf,
    /// The digest checked before the launch.
    pub expected: String,
    /// The copy's digest on the machine.
    pub remote: String,
    /// The executor's file's digest after the copy.
    pub local: String,
}

/// The static Linux `ah` a plain instance is given, checked before anything
/// is launched: a readable regular file, and its SHA-256, against which the
/// copy is checked on both ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionGuestBinary {
    path: PathBuf,
    digest: String,
}

impl SessionGuestBinary {
    /// The binary `setting` names ([`PLAIN_BASE_AH_BINARY_SETTING`]), or why
    /// a session cannot be launched on the plain base: unset, not absolute,
    /// not a readable regular file.
    pub fn prepare(setting: Option<&Path>) -> Result<Self, SessionGuestError> {
        let path = setting.ok_or(SessionGuestError::NoAhBinary)?;
        let refused = |reason: String| SessionGuestError::AhBinary {
            path: path.to_path_buf(),
            reason,
        };
        if !path.is_absolute() {
            return Err(refused("not an absolute path".to_string()));
        }
        let metadata = std::fs::metadata(path).map_err(|e| refused(e.to_string()))?;
        if !metadata.is_file() {
            return Err(refused("not a regular file".to_string()));
        }
        if metadata.len() == 0 {
            return Err(refused("an empty file".to_string()));
        }
        let digest =
            ah_cache_algebra::digest::file_address(path).map_err(|e| refused(e.to_string()))?;
        Ok(Self {
            path: path.to_path_buf(),
            digest,
        })
    }

    /// The configured path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Its SHA-256 when it was prepared (`sha256:<hex>`).
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

/// The tail of a step's output for a diagnostic.
fn tail(stdout: &str, stderr: &str) -> String {
    let text = format!("{stdout}{stderr}");
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(30)..].join("\n")
}

/// Run `script` as the administrator and fail with `step` unless it exits 0;
/// returns its standard output.
fn step(
    target: &mut dyn TargetChannel,
    step: &'static str,
    script: &str,
) -> Result<String, SessionGuestError> {
    let output = target.run(script)?;
    if output.status != 0 {
        return Err(SessionGuestError::StepFailed {
            target: target.declaration().name.clone(),
            step,
            status: output.status,
            output: tail(&output.stdout, &output.stderr),
        });
    }
    Ok(output.stdout)
}

/// Copy `binary` to the machine, check it, and run the session base image
/// template's provisioning steps as root (module docs, step 1). `staging`
/// is a scratch directory on the machine (normally
/// [`DEFAULT_PROVISIONING_STAGING`]); it is created root-only and removed
/// afterwards, whether the steps succeed or not.
pub fn provision_session_guest(
    target: &mut dyn TargetChannel,
    binary: &SessionGuestBinary,
    staging: &str,
) -> Result<(), SessionGuestError> {
    let staging_q = shell_quote(staging);
    step(
        target,
        "preparing the provisioning directory",
        &format!(
            "set -euo pipefail\nrm -rf -- {staging_q}\ninstall -d -m 0700 -o root -g root {staging_q}\n"
        ),
    )?;
    let result = provision_in(target, binary, staging);
    let _ = target.run(&format!("rm -rf -- {staging_q}\n"));
    result
}

fn provision_in(
    target: &mut dyn TargetChannel,
    binary: &SessionGuestBinary,
    staging: &str,
) -> Result<(), SessionGuestError> {
    for file in &PROVISIONING_FILES {
        target.write(file.contents, &format!("{staging}/{}", file.name))?;
    }
    let remote_ah = format!("{staging}/ah");
    target.put(&binary.path, &remote_ah)?;
    // Both ends: the copy on the machine, and the executor's file as it was
    // read for the copy, must be the binary checked before the launch.
    let remote = remote_sha256(target, &remote_ah)?;
    let local = ah_cache_algebra::digest::file_address(&binary.path)
        .unwrap_or_else(|e| format!("unreadable ({e})"));
    if remote != binary.digest || local != binary.digest {
        return Err(SessionGuestError::ChecksumMismatch {
            details: Box::new(ChecksumMismatchDetails {
                target: target.declaration().name.clone(),
                path: binary.path.clone(),
                expected: binary.digest.clone(),
                remote,
                local,
            }),
        });
    }
    let staging_q = shell_quote(staging);
    let ah_q = shell_quote(&remote_ah);
    // The template's order (`aws-session-base.pkr.hcl`): install-ah.sh with
    // the uploaded binary, then the session services from the same
    // directory's unit files.
    step(
        target,
        "the session base image's provisioning (install-ah.sh, install-ah-session-services.sh)",
        &format!(
            "set -euo pipefail\ncd {staging_q}\nchmod 0755 {ah_q}\n\
             AH_BINARY={ah_q} bash {staging_q}/install-ah.sh\n\
             bash {staging_q}/install-ah-session-services.sh {staging_q}\n"
        ),
    )?;
    Ok(())
}

/// The script that publishes the handoff written at [`HANDOFF_TEMP`] as
/// [`GUEST_BOOTSTRAP_JSON_PATH`] and starts [`BOOTSTRAP_UNIT`]. It refuses
/// anything but a regular file with one link, makes it `root:root` `0600`
/// before it is renamed into place, and checks that the oneshot consumed
/// it. On failure it removes the handoff, so the token is not left behind.
fn handoff_script() -> String {
    let temp = shell_quote(HANDOFF_TEMP);
    let handoff = shell_quote(GUEST_BOOTSTRAP_JSON_PATH);
    format!(
        r#"set -euo pipefail
t={temp}
h={handoff}
fail() {{ rm -f -- "$t" "$h"; echo "$1" >&2; exit 1; }}
[ -f "$t" ] && [ ! -L "$t" ] || fail "the handoff was not written as a regular file"
chown root:root "$t"
chmod 0600 "$t"
[ "$(stat -c %h "$t")" = 1 ] || fail "the handoff has more than one link"
mv -fT -- "$t" "$h"
echo "handoff $(stat -c '%U:%G %a %h' "$h")"
if ! systemctl start {unit}; then
  journalctl -u {unit} -n 40 --no-pager >&2 || true
  fail "{unit} failed"
fi
[ ! -e "$h" ] || fail "{unit} left the handoff $h in place"
echo "bootstrap $(systemctl is-active {unit})"
"#,
        unit = BOOTSTRAP_UNIT,
    )
}

/// Hand the machine its BI1 payload through the canonical transient handoff
/// and start the bootstrap oneshot (module docs, step 3). Fails unless the
/// handoff was published `root:root` `0600` with one link and the oneshot
/// consumed it.
pub fn hand_over_bootstrap(
    target: &mut dyn TargetChannel,
    payload: &BootstrapPayload,
) -> Result<(), SessionGuestError> {
    let json = serde_json::to_vec(payload).map_err(|e| SessionGuestError::StepFailed {
        target: target.declaration().name.clone(),
        step: "rendering the enrollment payload",
        status: -1,
        output: e.to_string(),
    })?;
    if let Err(error) = target.write(&json, HANDOFF_TEMP) {
        let _ = target.run(&format!("rm -f -- {}\n", shell_quote(HANDOFF_TEMP)));
        return Err(error.into());
    }
    let stdout = step(
        target,
        "handing over the enrollment payload",
        &handoff_script(),
    )?;
    if !stdout.lines().any(|l| l.trim() == "handoff root:root 600 1") {
        return Err(SessionGuestError::StepFailed {
            target: target.declaration().name.clone(),
            step: "handing over the enrollment payload",
            status: 0,
            output: format!("the handoff was not published root:root 0600 with one link: {stdout}"),
        });
    }
    Ok(())
}

/// Remove `public_key` (an OpenSSH public key line; matched by its key
/// field) from `user`'s `authorized_keys`, and fail unless it is gone.
pub fn revoke_authorized_key(
    target: &mut dyn TargetChannel,
    user: &str,
    public_key: &str,
) -> Result<(), SessionGuestError> {
    let key = public_key.split_whitespace().nth(1).unwrap_or_default();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b)) {
        return Err(SessionGuestError::StepFailed {
            target: target.declaration().name.clone(),
            step: "revoking the launcher's SSH key",
            status: -1,
            output: "not an OpenSSH public key line".to_string(),
        });
    }
    let user = shell_quote(user);
    let key = shell_quote(key);
    step(
        target,
        "revoking the launcher's SSH key",
        &format!(
            r#"set -euo pipefail
home="$(getent passwd {user} | cut -d: -f6)"
f="$home/.ssh/authorized_keys"
if [ -f "$f" ] && [ ! -L "$f" ]; then
  tmp="$(mktemp "$f.XXXXXX")"
  grep -vF -- {key} "$f" >"$tmp" || true
  chown --reference="$f" "$tmp"
  chmod --reference="$f" "$tmp"
  mv -f -- "$tmp" "$f"
fi
! grep -qF -- {key} "$f" 2>/dev/null
"#
        ),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    //! allowed_mocks: `Recorder` stands in for the channel to a machine, to
    //! observe what each step sends (scripts, written and copied files) and
    //! to make the copy come out different, which a real channel does not
    //! do on demand. The scripts themselves run on a real Ubuntu guest in
    //! the NSP10 VM tests (`crates/ah-cli/tests/nsp10_plain_ami_fallback.rs`).
    use super::*;
    use crate::delivery::{TargetDeclaration, TargetOutput};

    /// A channel that records what it is asked and answers `sha256sum` with
    /// the digest of what was copied (or of other bytes, when `corrupt`).
    struct Recorder {
        declaration: TargetDeclaration,
        scripts: Vec<String>,
        writes: Vec<(String, Vec<u8>)>,
        puts: Vec<(PathBuf, String)>,
        copied: Vec<u8>,
        corrupt: bool,
        fail_step: Option<&'static str>,
        handoff_line: &'static str,
    }

    impl Recorder {
        fn new() -> Self {
            Self {
                declaration: TargetDeclaration::without_images("recorder"),
                scripts: Vec::new(),
                writes: Vec::new(),
                puts: Vec::new(),
                copied: Vec::new(),
                corrupt: false,
                fail_step: None,
                handoff_line: "handoff root:root 600 1",
            }
        }
    }

    impl TargetChannel for Recorder {
        fn declaration(&self) -> &TargetDeclaration {
            &self.declaration
        }
        fn run(&mut self, script: &str) -> Result<TargetOutput, DeliveryError> {
            self.scripts.push(script.to_string());
            let ok = |stdout: String| TargetOutput {
                status: 0,
                stdout,
                stderr: String::new(),
            };
            if let Some(marker) = self.fail_step {
                if script.contains(marker) {
                    return Ok(TargetOutput {
                        status: 3,
                        stdout: String::new(),
                        stderr: format!("{marker} failed here"),
                    });
                }
            }
            if script.contains("sha256sum") {
                use sha2::Digest as _;
                let mut bytes = self.copied.clone();
                if self.corrupt {
                    bytes.push(b'!');
                }
                return Ok(ok(format!(
                    "{}\n",
                    hex::encode(sha2::Sha256::digest(&bytes))
                )));
            }
            if script.contains("systemctl start") {
                return Ok(ok(format!("{}\nbootstrap active\n", self.handoff_line)));
            }
            Ok(ok(String::new()))
        }
        fn put(&mut self, local: &Path, remote: &str) -> Result<(), DeliveryError> {
            self.copied = std::fs::read(local).expect("read");
            self.puts.push((local.to_path_buf(), remote.to_string()));
            Ok(())
        }
        fn write(&mut self, contents: &[u8], remote: &str) -> Result<(), DeliveryError> {
            self.writes.push((remote.to_string(), contents.to_vec()));
            Ok(())
        }
    }

    fn binary(dir: &Path) -> SessionGuestBinary {
        let path = dir.join("ah");
        std::fs::write(&path, b"\x7fELF not really ah").unwrap();
        SessionGuestBinary::prepare(Some(&path)).unwrap()
    }

    /// Unset, relative, missing, a directory and an empty file are refused,
    /// naming the setting; a file is accepted with its SHA-256.
    #[test]
    fn the_ah_binary_must_be_configured_and_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let err = SessionGuestBinary::prepare(None).unwrap_err().to_string();
        assert!(
            err.contains("[cloud.aws] plain-base-ah-binary is not set"),
            "{err}"
        );
        for (path, why) in [
            (PathBuf::from("ah"), "not an absolute path"),
            (dir.path().join("missing"), "No such file"),
            (dir.path().to_path_buf(), "not a regular file"),
        ] {
            let err = SessionGuestBinary::prepare(Some(&path)).unwrap_err().to_string();
            assert!(
                err.contains(PLAIN_BASE_AH_BINARY_SETTING) && err.contains(why),
                "{err}"
            );
        }
        let empty = dir.path().join("empty");
        std::fs::write(&empty, b"").unwrap();
        let err = SessionGuestBinary::prepare(Some(&empty)).unwrap_err().to_string();
        assert!(err.contains("an empty file"), "{err}");
        let ok = binary(dir.path());
        assert_eq!(
            ok.digest(),
            ah_cache_algebra::digest::file_address(ok.path()).unwrap()
        );
    }

    /// The template's six files are written into the root-only staging
    /// directory, the binary is copied there and checked, the template's
    /// two scripts run in its order with `AH_BINARY`, and the staging
    /// directory is removed at the end.
    #[test]
    fn provisioning_runs_the_templates_steps_in_order_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let ah = binary(dir.path());
        let mut channel = Recorder::new();
        provision_session_guest(&mut channel, &ah, DEFAULT_PROVISIONING_STAGING).unwrap();
        let written: Vec<&str> = channel.writes.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(
            written,
            [
                "/var/tmp/ah-session-guest/install-ah.sh",
                "/var/tmp/ah-session-guest/install-ah-session-services.sh",
                "/var/tmp/ah-session-guest/ah-server-enrollment-agent.service",
                "/var/tmp/ah-session-guest/ah-bootstrap-from-carrier.service",
                "/var/tmp/ah-session-guest/install-imds-firewall.sh",
                "/var/tmp/ah-session-guest/ah-imds-firewall.service",
            ]
        );
        // The repository's own files, byte for byte.
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        assert_eq!(
            channel.writes[0].1,
            std::fs::read(repo.join("infra/packer/scripts/install-ah.sh")).unwrap()
        );
        assert_eq!(
            channel.writes[1].1,
            std::fs::read(
                repo.join("packaging/sc27-base-images/ubuntu/install-ah-session-services.sh")
            )
            .unwrap()
        );
        assert_eq!(channel.puts.len(), 1);
        assert_eq!(channel.puts[0].1, "/var/tmp/ah-session-guest/ah");
        let scripts = &channel.scripts;
        assert!(
            scripts[0].contains("install -d -m 0700 -o root -g root"),
            "{scripts:?}"
        );
        assert!(
            scripts[1].contains("sha256sum '/var/tmp/ah-session-guest/ah'"),
            "{scripts:?}"
        );
        let provision = &scripts[2];
        let install = provision.find("AH_BINARY='/var/tmp/ah-session-guest/ah' bash").unwrap();
        let services = provision.find("install-ah-session-services.sh '").unwrap();
        assert!(install < services, "{provision}");
        assert_eq!(
            scripts.last().unwrap(),
            "rm -rf -- '/var/tmp/ah-session-guest'\n"
        );
    }

    /// A copy whose digest is not the prepared binary's stops before any
    /// provisioning step runs, and the staging directory is still removed.
    #[test]
    fn a_checksum_mismatch_stops_before_provisioning() {
        let dir = tempfile::tempdir().unwrap();
        let ah = binary(dir.path());
        let mut channel = Recorder::new();
        channel.corrupt = true;
        let err =
            provision_session_guest(&mut channel, &ah, DEFAULT_PROVISIONING_STAGING).unwrap_err();
        assert!(
            matches!(err, SessionGuestError::ChecksumMismatch { .. }),
            "{err}"
        );
        assert!(
            !channel.scripts.iter().any(|s| s.contains("install-ah.sh")),
            "{:?}",
            channel.scripts
        );
        assert_eq!(
            channel.scripts.last().unwrap(),
            "rm -rf -- '/var/tmp/ah-session-guest'\n"
        );

        // The executor's file changed after it was checked: refused too.
        let mut channel = Recorder::new();
        std::fs::write(ah.path(), b"\x7fELF another binary").unwrap();
        let err =
            provision_session_guest(&mut channel, &ah, DEFAULT_PROVISIONING_STAGING).unwrap_err();
        assert!(
            matches!(err, SessionGuestError::ChecksumMismatch { .. }),
            "{err}"
        );
    }

    /// A failing provisioning script is reported with its output.
    #[test]
    fn a_failed_provisioning_step_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let ah = binary(dir.path());
        let mut channel = Recorder::new();
        channel.fail_step = Some("install-ah-session-services.sh '");
        let err = provision_session_guest(&mut channel, &ah, DEFAULT_PROVISIONING_STAGING)
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("exit 3") && err.contains("failed here"),
            "{err}"
        );
    }

    fn payload() -> BootstrapPayload {
        use ah_cloud_bootstrap::{CreatorCredential, EnrollmentDetails, EnrollmentMethod};
        BootstrapPayload::new(
            "vm-unit",
            "org-unit",
            "proj-unit",
            CreatorCredential {
                ssh_authorized_key: String::new(),
                ssh_from_cidrs: vec![],
                ssh_user: "agent".to_string(),
                purpose: "unit".to_string(),
            },
            EnrollmentDetails {
                server_url: "https://ah.example.net".to_string(),
                fleet_url: None,
                server_spiffe_id: "spiffe://ah.local/ah/serve/unit".to_string(),
                server_tls_pin_sha256: "ab".repeat(32),
                method: EnrollmentMethod::JwtToken,
                token: Some("unit-enrollment-token".to_string()),
                token_jti: Some("jti".to_string()),
                token_expires_at: None,
                iid_attestor: None,
                feature_set_hint: vec![],
            },
        )
    }

    /// The payload is written as a file over the channel's input (never in
    /// a script), owner-only, then published at the canonical path after
    /// the `root:root` `0600` one-link checks, and the oneshot is started
    /// and must consume it.
    #[test]
    fn the_handoff_travels_as_a_file_and_is_checked_before_and_after() {
        let mut channel = Recorder::new();
        hand_over_bootstrap(&mut channel, &payload()).unwrap();
        assert_eq!(channel.writes.len(), 1);
        let (path, bytes) = &channel.writes[0];
        assert_eq!(path, HANDOFF_TEMP);
        let parsed: BootstrapPayload = serde_json::from_slice(bytes).unwrap();
        assert_eq!(parsed, payload());
        assert!(
            channel.scripts.iter().all(|s| !s.contains("unit-enrollment-token")),
            "the payload is never in a script: {:?}",
            channel.scripts
        );
        let script = &channel.scripts[0];
        for needle in [
            "chown root:root \"$t\"",
            "chmod 0600 \"$t\"",
            "stat -c %h \"$t\"",
            "mv -fT -- \"$t\" \"$h\"",
            "systemctl start ah-bootstrap-from-carrier.service",
            "[ ! -e \"$h\" ]",
            "h='/var/lib/ah/bootstrap.json'",
        ] {
            assert!(script.contains(needle), "{needle} in {script}");
        }

        // A handoff that was not published as required is a failure.
        let mut channel = Recorder::new();
        channel.handoff_line = "handoff ah-enroll:ah-enroll 644 1";
        let err = hand_over_bootstrap(&mut channel, &payload()).unwrap_err().to_string();
        assert!(err.contains("root:root 0600"), "{err}");
    }

    /// Only an OpenSSH key line is revoked, matched by its key field.
    #[test]
    fn revoking_takes_a_key_line() {
        let mut channel = Recorder::new();
        revoke_authorized_key(&mut channel, "ubuntu", "ssh-ed25519 AAAAC3Nza+/= ah-plain").unwrap();
        assert!(channel.scripts[0].contains("grep -vF -- 'AAAAC3Nza+/='"));
        assert!(channel.scripts[0].contains("getent passwd 'ubuntu'"));
        let err = revoke_authorized_key(&mut channel, "ubuntu", "ssh-ed25519 'x; rm -rf /'")
            .unwrap_err()
            .to_string();
        assert!(err.contains("not an OpenSSH public key line"), "{err}");
    }
}
