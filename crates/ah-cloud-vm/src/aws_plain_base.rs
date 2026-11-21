// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// cspell:ignore deletekeys genkeytypes pwauth AAAAIK AAAAB Blbn Xktdj EAAAAA clientkeyclientkeyclientkey hostkeyhostkeyhostkeyhost

//! The launch document of a plain base image (NSP10's fallback,
//! `specs/Cloud-VM-Adapters.md` § "Targets without a session image").
//!
//! An account or region without the session base image gets the plain base
//! image instead (Canonical's Ubuntu 24.04, [`crate::aws_images`]), which
//! runs no enrollment agent. The launcher reaches it over SSH as the image's
//! administrator ([`crate::aws_images::PLAIN_BASE_ADMIN_USER`]) and delivers
//! the starting point over that channel afterwards; nothing large ever goes
//! into `UserData`.
//!
//! The channel is set up by the launch itself, the way a session's local
//! guest is (`specs/Executor-Enrollment.md` §3.1.1, D2): the launcher mints a
//! client key pair and the instance's **host** key pair for this launch
//! alone, puts the client's public key and the host key pair into the
//! cloud-config, and pins the host's public key before the first
//! connection. cloud-init installs the host key and generates no other
//! (`ssh_genkeytypes: []`), so the instance presents exactly the pinned key
//! and the connection is never trust-on-first-use.
//!
//! The private host key is in the user data, which the instance's own
//! processes can read from its metadata service and principals of the
//! account can read through `DescribeInstanceAttribute`. Neither learns a
//! secret beyond this launch: the key exists for this instance alone, is
//! never reused, and the processes and principals that can read it already
//! control the instance it identifies. The client's private key never leaves
//! the launcher.
//!
//! References:
//! - cloud-init `ssh` module (`ssh_keys`, `ssh_genkeytypes`,
//!   `ssh_deletekeys`, `ssh_authorized_keys`, `disable_root`):
//!   <https://cloudinit.readthedocs.io/en/latest/reference/modules.html#ssh>
//! - cloud-init `set_passwords` (`ssh_pwauth`):
//!   <https://cloudinit.readthedocs.io/en/latest/reference/modules.html#set-passwords>
//! - EC2 user data: <https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/user-data.html>

use ah_cloud_bootstrap::AWS_MAX_IN_BAND_USER_DATA_BYTES;
use ah_vm::VmError;

/// The SSH access a plain base launch sets up. Its `Debug` leaves the
/// private host key out.
#[derive(Clone, PartialEq, Eq)]
pub struct PlainBaseAccess {
    /// The launcher's client public key (an OpenSSH `ssh-ed25519` line),
    /// authorized for the image's administrator.
    pub authorized_key: String,
    /// The instance's host private key (OpenSSH format), minted for this
    /// launch.
    pub host_private_key: String,
    /// Its public half (an OpenSSH `ssh-ed25519` line), which the launcher
    /// pins.
    pub host_public_key: String,
}

impl std::fmt::Debug for PlainBaseAccess {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlainBaseAccess")
            .field("authorized_key", &self.authorized_key)
            .field("host_private_key", &"<redacted>")
            .field("host_public_key", &self.host_public_key)
            .finish()
    }
}

/// Whether `line` is one OpenSSH `ssh-ed25519` public key line.
fn is_ed25519_public_line(line: &str) -> bool {
    let line = line.trim();
    let mut fields = line.split_whitespace();
    !line.contains('\n')
        && fields.next() == Some("ssh-ed25519")
        && fields.next().is_some_and(|key| {
            !key.is_empty() && key.bytes().all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        })
}

/// The `#cloud-config` user data of a plain base launch: the launcher's key
/// for the default administrator, the pre-generated host key and no
/// generated one, no password login, no root login. Written as JSON, which
/// YAML reads unchanged, so no value can break out of its string (as the
/// local guest's user data is). Refused, naming its size and the limit, when
/// a key is not what it should be or the document exceeds AWS's 8 KiB
/// in-band limit (`Cloud-VM-Bootstrap-Wire.md` §3, AWS note); the refusal
/// never echoes the private key.
pub fn plain_base_user_data(access: &PlainBaseAccess) -> Result<String, VmError> {
    if !is_ed25519_public_line(&access.authorized_key) {
        return Err(VmError::OperationFailed(
            "the plain base launch's authorized key is not an ssh-ed25519 public key line".into(),
        ));
    }
    if !is_ed25519_public_line(&access.host_public_key) {
        return Err(VmError::OperationFailed(
            "the plain base launch's host public key is not an ssh-ed25519 public key line".into(),
        ));
    }
    let private = access.host_private_key.trim();
    if !(private.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----")
        && private.ends_with("-----END OPENSSH PRIVATE KEY-----"))
    {
        return Err(VmError::OperationFailed(
            "the plain base launch's host private key is not an OpenSSH private key".into(),
        ));
    }
    let config = serde_json::json!({
        "disable_root": true,
        "ssh_pwauth": false,
        "ssh_authorized_keys": [access.authorized_key.trim()],
        "ssh_deletekeys": true,
        "ssh_genkeytypes": [],
        "ssh_keys": {
            "ed25519_private": format!("{private}\n"),
            "ed25519_public": access.host_public_key.trim(),
        },
    });
    let rendered = format!(
        "#cloud-config\n{}\n",
        serde_json::to_string_pretty(&config).map_err(|e| VmError::OperationFailed(format!(
            "render the plain base user data: {e}"
        )))?
    );
    let limit = AWS_MAX_IN_BAND_USER_DATA_BYTES as usize;
    if rendered.len() > limit {
        return Err(VmError::OperationFailed(format!(
            "the plain base launch's user data is {} bytes, over AWS's {limit}-byte in-band limit",
            rendered.len()
        )));
    }
    Ok(rendered)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PUBLIC: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10clientkeyclientkeyclientkeyAA nsp10";
    const HOST: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIK0nsp10hostkeyhostkeyhostkeyhostAA host";
    const PRIVATE: &str = "-----BEGIN OPENSSH PRIVATE KEY-----\nb3BlbnNzaC1rZXktdjEAAAAA-nsp10-secret\n-----END OPENSSH PRIVATE KEY-----\n";

    fn access() -> PlainBaseAccess {
        PlainBaseAccess {
            authorized_key: PUBLIC.to_string(),
            host_private_key: PRIVATE.to_string(),
            host_public_key: HOST.to_string(),
        }
    }

    /// The document authorizes the launcher's key, installs exactly the
    /// pinned host key, and fits AWS's in-band limit; a malformed key is
    /// refused without echoing the private key, and so is an oversize
    /// document.
    #[test]
    fn plain_base_user_data_carries_the_access_and_nothing_else() {
        let rendered = plain_base_user_data(&access()).unwrap();
        let (head, body) = rendered.split_once('\n').unwrap();
        assert_eq!(head, "#cloud-config");
        let parsed: serde_json::Value = serde_json::from_str(body).unwrap();
        assert_eq!(parsed["ssh_authorized_keys"], serde_json::json!([PUBLIC]));
        assert_eq!(parsed["ssh_keys"]["ed25519_public"], HOST);
        assert_eq!(parsed["ssh_keys"]["ed25519_private"], PRIVATE);
        assert_eq!(parsed["ssh_genkeytypes"], serde_json::json!([]));
        assert_eq!(parsed["ssh_pwauth"], false);
        assert_eq!(parsed["disable_root"], true);
        assert!(
            parsed.get("users").is_none(),
            "the image's default user is kept"
        );
        assert!(rendered.len() <= AWS_MAX_IN_BAND_USER_DATA_BYTES as usize);
        assert!(!format!("{:?}", access()).contains("nsp10-secret"));

        let mut bad = access();
        bad.authorized_key = format!("{PUBLIC}\nssh-ed25519 AAAA other");
        assert!(plain_base_user_data(&bad).is_err());
        let mut bad = access();
        bad.host_public_key = "ssh-rsa AAAAB3 host".to_string();
        assert!(plain_base_user_data(&bad).is_err());
        let mut bad = access();
        bad.host_private_key = "nsp10-secret".to_string();
        let err = plain_base_user_data(&bad).unwrap_err().to_string();
        assert!(!err.contains("nsp10-secret"), "{err}");

        let mut big = access();
        big.host_private_key = format!(
            "-----BEGIN OPENSSH PRIVATE KEY-----\n{}\n-----END OPENSSH PRIVATE KEY-----\n",
            "A".repeat(9000)
        );
        let err = plain_base_user_data(&big).unwrap_err().to_string();
        assert!(err.contains("8192-byte in-band limit"), "{err}");
        assert!(!err.contains("AAAAAAAA"), "{err}");
    }
}
