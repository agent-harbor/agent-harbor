// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The **features** of a commit that identify its author
//! (`specs/VCS-Activity-Metrics.md` § "Author identity", "Features";
//! milestone VAM-M3): the email (after `.mailmap`), a forge account read
//! from a GitHub or GitLab no-reply address, and the key of the commit's
//! signature.
//!
//! Signatures are **parsed, not verified**: everything here reads bytes the
//! commit object itself carries (its `gpgsig` header, as `git log
//! --pretty=raw` prints it), and nothing runs `gpg`, `ssh-keygen` or any
//! other program, or reads a keyring. A parsed key is a claim of the same
//! strength as an email (decided 2026-11-26, spec Q4).
//!
//! * **OpenPGP** (<https://www.rfc-editor.org/rfc/rfc9580>): the ASCII
//!   armor (§ 6.2) is decoded, the signature packet (§ 5.2) read, and its
//!   Issuer Fingerprint subpacket (§ 5.2.3.35) taken, else its Issuer Key ID
//!   subpacket (§ 5.2.3.12), else a version 3 signature's key id.
//! * **SSH** (<https://github.com/openssh/openssh-portable/blob/master/PROTOCOL.sshsig>):
//!   the armored blob carries the signer's public key; its fingerprint is
//!   `SHA256:` and the unpadded base64 of the SHA-256 of that key blob, what
//!   `ssh-keygen -l` prints (<https://man.openbsd.org/ssh-keygen>).
//! * An X.509 (`gpgsm`) signature yields no feature.
//!
//! The forge import (VAM-M4) also reads public keys a forge lists: an SSH
//! public key line ([`ssh_fingerprint_of_public_key`]) and an armored
//! OpenPGP public key block ([`openpgp_public_key_fingerprints`]), whose
//! fingerprints are computed from the key packets (RFC 9580 § 5.5.4), again
//! with no program run.

use std::collections::HashMap;

use ah_config_types::vcs_activity_metrics::{normalize_email, normalize_openpgp_key};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
use sha2::{Digest as _, Sha256};

/// A kind of feature, in the order the registry resolves them (spec
/// § "Resolution": a key outranks an email, because a key needs the private
/// key to sign with while an email is free text in the commit).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FeatureKind {
    /// An SSH signing key's `SHA256:` fingerprint.
    SshKey,
    /// An OpenPGP signing key's fingerprint or key id.
    OpenpgpKey,
    /// A forge account (`github:<id>`, `gitlab:<id>`, `gitlab:<host>:<id>`).
    ForgeAccount,
    /// A normalized email.
    Email,
}

impl FeatureKind {
    /// Every kind, in resolution order.
    pub const ALL: [FeatureKind; 4] = [
        Self::SshKey,
        Self::OpenpgpKey,
        Self::ForgeAccount,
        Self::Email,
    ];

    /// The stored spelling (`vcs_author_features.kind`).
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SshKey => "ssh_key",
            Self::OpenpgpKey => "openpgp_key",
            Self::ForgeAccount => "forge_account",
            Self::Email => "email",
        }
    }

    /// Parse the stored spelling.
    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|kind| kind.as_str() == text)
    }
}

/// The signing key of a commit: its kind ([`FeatureKind::SshKey`] or
/// [`FeatureKind::OpenpgpKey`]) and normalized value.
pub type SigningKey = (FeatureKind, String);

/// A forge account read from a no-reply address, and the login it names
/// (display data).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NoReplyAccount {
    /// The normalized account (`github:12345`).
    pub account: String,
    /// The login or username the address carries.
    pub login: String,
}

/// The forge account a no-reply address names, with no API call:
///
/// * GitHub: `<id>+<login>@users.noreply.github.com`
///   (<https://docs.github.com/en/account-and-profile/setting-up-and-managing-your-personal-account-on-github/managing-email-preferences/setting-your-commit-email-address>),
///   `github:<id>`. The older `<login>@users.noreply.github.com` carries no
///   id and names no account.
/// * GitLab: `<id>-<username>@users.noreply.<host>`
///   (<https://docs.gitlab.com/user/profile/#use-an-automatically-generated-private-commit-email>),
///   `gitlab:<id>` on gitlab.com and `gitlab:<host>:<id>` elsewhere.
pub fn forge_account_of_email(email: &str) -> Option<NoReplyAccount> {
    let email = normalize_email(email);
    let (local, domain) = email.rsplit_once('@')?;
    let digits =
        |id: &str| !id.is_empty() && id.len() <= 20 && id.bytes().all(|b| b.is_ascii_digit());
    if domain == "users.noreply.github.com" {
        let (id, login) = local.split_once('+')?;
        return (digits(id) && !login.is_empty()).then(|| NoReplyAccount {
            account: format!("github:{id}"),
            login: login.to_string(),
        });
    }
    let host = domain.strip_prefix("users.noreply.")?;
    if host.is_empty() || !host.contains('.') {
        return None;
    }
    let (id, username) = local.split_once('-')?;
    if !digits(id) || username.is_empty() {
        return None;
    }
    let account = if host == "gitlab.com" {
        format!("gitlab:{id}")
    } else {
        format!("gitlab:{host}:{id}")
    };
    Some(NoReplyAccount {
        account,
        login: username.to_string(),
    })
}

/// The `SHA256:` fingerprint of an SSH public key blob (the wire form,
/// RFC 4253 § 6.6).
fn ssh_fingerprint_of_blob(blob: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(Sha256::digest(blob)))
}

/// The SSH key types a public key line may start with
/// (<https://man.openbsd.org/sshd#AUTHORIZED_KEYS_FILE_FORMAT>).
fn is_ssh_key_type(word: &str) -> bool {
    word.starts_with("ssh-")
        || word.starts_with("ecdsa-sha2-")
        || word.starts_with("sk-ssh-")
        || word.starts_with("sk-ecdsa-sha2-")
}

/// Read one SSH wire `string` (a 32-bit big-endian length, then the bytes)
/// at `*at`, advancing it.
fn ssh_string<'a>(bytes: &'a [u8], at: &mut usize) -> Option<&'a [u8]> {
    let length = bytes.get(*at..*at + 4)?;
    let length = u32::from_be_bytes([length[0], length[1], length[2], length[3]]) as usize;
    let start = *at + 4;
    let value = bytes.get(start..start.checked_add(length)?)?;
    *at = start + length;
    Some(value)
}

/// The fingerprint of an SSH public key line (`ssh-ed25519 AAAA… comment`,
/// with or without Git's `key::` prefix), or `None` when it is not one: the
/// blob must decode and name the line's key type.
pub fn ssh_fingerprint_of_public_key(line: &str) -> Option<String> {
    let line = line.trim();
    let line = line.strip_prefix("key::").unwrap_or(line);
    let mut words = line.split_whitespace();
    let kind = words.next()?;
    if !is_ssh_key_type(kind) {
        return None;
    }
    let blob = STANDARD.decode(words.next()?).ok()?;
    let mut at = 0;
    (ssh_string(&blob, &mut at)? == kind.as_bytes()).then(|| ssh_fingerprint_of_blob(&blob))
}

/// The base64 body of an ASCII-armored block: the lines between `begin` and
/// the next `-----END`, without armor headers (`Key: value` lines before the
/// first blank line), blank lines or the `=` checksum line.
fn armor_body(text: &str, begin: &str) -> Option<Vec<u8>> {
    let mut lines = text.lines().map(str::trim);
    lines.by_ref().find(|line| *line == begin)?;
    let mut body = String::new();
    let mut in_headers = true;
    for line in lines {
        if line.starts_with("-----END") {
            return STANDARD.decode(body.as_bytes()).ok();
        }
        if line.is_empty() {
            in_headers = false;
            continue;
        }
        if in_headers && line.contains(": ") {
            continue;
        }
        in_headers = false;
        if line.starts_with('=') {
            continue;
        }
        body.push_str(line);
    }
    None
}

/// The signer of an SSH signature blob: the fingerprint of the public key
/// it carries.
fn ssh_signature_key(blob: &[u8]) -> Option<String> {
    let rest = blob.strip_prefix(b"SSHSIG")?;
    let mut at = 4; // the version
    rest.get(..4)?;
    let key = ssh_string(rest, &mut at)?;
    (!key.is_empty()).then(|| ssh_fingerprint_of_blob(key))
}

/// The body of the first OpenPGP packet of `bytes`, if it is a signature
/// packet (tag 2), in either header format (RFC 9580 § 4.2).
fn signature_packet(bytes: &[u8]) -> Option<&[u8]> {
    let first = *bytes.first()?;
    if first & 0x80 == 0 {
        return None;
    }
    let (tag, length, start): (u8, usize, usize) = if first & 0x40 != 0 {
        let tag = first & 0x3f;
        let o1 = *bytes.get(1)? as usize;
        match o1 {
            0..=191 => (tag, o1, 2),
            192..=223 => (tag, ((o1 - 192) << 8) + *bytes.get(2)? as usize + 192, 3),
            255 => {
                let b = bytes.get(2..6)?;
                (
                    tag,
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                    6,
                )
            }
            // A partial body length: a signature packet is never partial;
            // read what there is.
            _ => (tag, bytes.len().saturating_sub(2), 2),
        }
    } else {
        let tag = (first >> 2) & 0x0f;
        match first & 0x03 {
            0 => (tag, *bytes.get(1)? as usize, 2),
            1 => {
                let b = bytes.get(1..3)?;
                (tag, u16::from_be_bytes([b[0], b[1]]) as usize, 3)
            }
            2 => {
                let b = bytes.get(1..5)?;
                (
                    tag,
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                    5,
                )
            }
            _ => (tag, bytes.len().saturating_sub(1), 1),
        }
    };
    if tag != 2 {
        return None;
    }
    bytes.get(start..start.checked_add(length)?.min(bytes.len()))
}

/// The packets of an OpenPGP packet sequence (RFC 9580 § 4.2): each
/// packet's tag and body, in either header format. The walk stops at the
/// first malformed or partial-length header (a key block is never
/// partial-length).
fn packets(mut bytes: &[u8]) -> Vec<(u8, &[u8])> {
    let mut found = Vec::new();
    while let Some(&first) = bytes.first() {
        if first & 0x80 == 0 {
            break;
        }
        let header: Option<(u8, usize, usize)> = if first & 0x40 != 0 {
            let tag = first & 0x3f;
            match bytes.get(1).copied() {
                Some(o1 @ 0..=191) => Some((tag, o1 as usize, 2)),
                Some(o1 @ 192..=223) => bytes
                    .get(2)
                    .map(|&o2| (tag, (((o1 as usize) - 192) << 8) + o2 as usize + 192, 3)),
                Some(255) => bytes.get(2..6).map(|b| {
                    (
                        tag,
                        u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                        6,
                    )
                }),
                _ => None,
            }
        } else {
            let tag = (first >> 2) & 0x0f;
            match first & 0x03 {
                0 => bytes.get(1).map(|&l| (tag, l as usize, 2)),
                1 => bytes.get(1..3).map(|b| (tag, u16::from_be_bytes([b[0], b[1]]) as usize, 3)),
                2 => bytes.get(1..5).map(|b| {
                    (
                        tag,
                        u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize,
                        5,
                    )
                }),
                _ => None,
            }
        };
        let Some((tag, length, start)) = header else {
            break;
        };
        let Some(body) = start.checked_add(length).and_then(|end| bytes.get(start..end)) else {
            break;
        };
        found.push((tag, body));
        bytes = &bytes[start + length..];
    }
    found
}

/// The fingerprints of the primary key and every subkey of an armored
/// OpenPGP public key block (`-----BEGIN PGP PUBLIC KEY BLOCK-----`, what
/// GitLab's `GET /users/:id/gpg_keys` returns as `key`,
/// <https://docs.gitlab.com/api/user_keys/>), as uppercase hex: a version 4
/// key's is the SHA-1 of `0x99`, the two-octet body length and the body (40
/// hex); a version 6 key's the SHA-256 of `0x9B`, the four-octet length and
/// the body (64 hex) (RFC 9580 § 5.5.4). Public-Key (tag 6) and
/// Public-Subkey (tag 14) packets of other versions are skipped. A block that
/// does not parse yields none. Nothing is verified.
pub fn openpgp_public_key_fingerprints(armored: &str) -> Vec<String> {
    use sha1::Sha1;
    let Some(bytes) = armor_body(armored, "-----BEGIN PGP PUBLIC KEY BLOCK-----") else {
        return Vec::new();
    };
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02X}")).collect::<String>();
    let mut prints = Vec::new();
    for (tag, body) in packets(&bytes) {
        if !matches!(tag, 6 | 14) {
            continue;
        }
        let print = match body.first() {
            Some(4) => {
                let Ok(length) = u16::try_from(body.len()) else {
                    continue;
                };
                let mut hasher = Sha1::new();
                hasher.update([0x99]);
                hasher.update(length.to_be_bytes());
                hasher.update(body);
                hex(&hasher.finalize())
            }
            Some(6) => {
                let Ok(length) = u32::try_from(body.len()) else {
                    continue;
                };
                let mut hasher = Sha256::new();
                hasher.update([0x9B]);
                hasher.update(length.to_be_bytes());
                hasher.update(body);
                hex(&hasher.finalize())
            }
            _ => continue,
        };
        if !prints.contains(&print) {
            prints.push(print);
        }
    }
    prints
}

/// The issuer of a run of signature subpackets (RFC 9580 § 5.2.3.7): the
/// Issuer Fingerprint (type 33) and the Issuer Key ID (type 16), as hex.
fn subpacket_issuers(mut data: &[u8]) -> (Option<String>, Option<String>) {
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02X}")).collect::<String>();
    let (mut fingerprint, mut key_id) = (None, None);
    while let Some(&o1) = data.first() {
        let (length, header) = match o1 {
            0..=191 => (o1 as usize, 1),
            192..=254 => match data.get(1) {
                Some(&o2) => ((((o1 as usize) - 192) << 8) + o2 as usize + 192, 2),
                None => break,
            },
            255 => match data.get(1..5) {
                Some(b) => (u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize, 5),
                None => break,
            },
        };
        let Some(body) = data.get(header..header + length) else {
            break;
        };
        if let Some((&kind, value)) = body.split_first() {
            match kind & 0x7f {
                33 => {
                    if let Some((_, print)) = value.split_first() {
                        if matches!(print.len(), 20 | 32) {
                            fingerprint = fingerprint.or_else(|| Some(hex(print)));
                        }
                    }
                }
                16 if value.len() == 8 => key_id = key_id.or_else(|| Some(hex(value))),
                _ => {}
            }
        }
        data = &data[header + length..];
    }
    (fingerprint, key_id)
}

/// The signer of an OpenPGP signature packet body (module documentation).
fn openpgp_signature_key(packet: &[u8]) -> Option<String> {
    let version = *packet.first()?;
    let issuer = match version {
        3 => {
            // version, 5, type, created (4), key id (8), …
            let id = packet.get(7..15)?;
            Some(id.iter().map(|b| format!("{b:02X}")).collect())
        }
        4..=6 => {
            // version, type, public-key algorithm, hash algorithm, then the
            // hashed and unhashed subpacket areas, each after its length:
            // two octets in a version 4 (and 5) signature, four in version 6.
            let wide = version == 6;
            let mut at = 4;
            let mut area = || -> Option<&[u8]> {
                let length = if wide {
                    let b = packet.get(at..at + 4)?;
                    at += 4;
                    u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize
                } else {
                    let b = packet.get(at..at + 2)?;
                    at += 2;
                    u16::from_be_bytes([b[0], b[1]]) as usize
                };
                let area = packet.get(at..at + length)?;
                at += length;
                Some(area)
            };
            let (hashed_print, hashed_id) = subpacket_issuers(area()?);
            let (unhashed_print, unhashed_id) = area().map(subpacket_issuers).unwrap_or_default();
            hashed_print.or(unhashed_print).or(hashed_id).or(unhashed_id)
        }
        _ => None,
    };
    issuer.and_then(|issuer| normalize_openpgp_key(&issuer))
}

/// The signing key of a commit's signature header value (the `gpgsig` text,
/// continuation spaces removed), or `None` for an unsigned commit, an X.509
/// signature, or one that does not parse.
pub fn signing_key_of_signature(signature: &str) -> Option<SigningKey> {
    if let Some(blob) = armor_body(signature, "-----BEGIN SSH SIGNATURE-----") {
        return ssh_signature_key(&blob).map(|key| (FeatureKind::SshKey, key));
    }
    let packets = armor_body(signature, "-----BEGIN PGP SIGNATURE-----")?;
    openpgp_signature_key(signature_packet(&packets)?).map(|key| (FeatureKind::OpenpgpKey, key))
}

/// The signature header of every commit of a `git log --pretty=raw` output,
/// by commit id: the value of the commit's `gpgsig` (or, in a SHA-256
/// repository, `gpgsig-sha256`) header with its continuation lines, or
/// `None` when the commit has none. A `mergetag` header's embedded tag
/// signature is the tag's, not the commit's, and is not read.
pub fn signature_headers(raw: &str) -> HashMap<String, Option<String>> {
    let mut headers = HashMap::new();
    let mut current: Option<String> = None;
    let mut in_header = false;
    let mut signature: Option<String> = None;
    let mut reading_signature = false;
    let mut finish = |current: &mut Option<String>, signature: &mut Option<String>| {
        if let Some(commit) = current.take() {
            headers.insert(commit, signature.take());
        }
    };
    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("commit ") {
            finish(&mut current, &mut signature);
            current = rest.split_whitespace().next().map(str::to_string);
            in_header = true;
            reading_signature = false;
            continue;
        }
        if !in_header {
            continue;
        }
        if line.is_empty() {
            in_header = false;
            reading_signature = false;
            continue;
        }
        if let Some(continued) = line.strip_prefix(' ') {
            if reading_signature {
                if let Some(text) = signature.as_mut() {
                    text.push('\n');
                    text.push_str(continued);
                }
            }
            continue;
        }
        reading_signature = false;
        let value = line.strip_prefix("gpgsig ").or_else(|| line.strip_prefix("gpgsig-sha256 "));
        if let Some(value) = value {
            if signature.is_none() {
                signature = Some(value.to_string());
                reading_signature = true;
            }
        }
    }
    finish(&mut current, &mut signature);
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real OpenPGP signature: an Ed25519 key made with `gpg
    /// --quick-gen-key` for these tests, `gpg --list-packets` shows issuer
    /// fingerprint 98495F57B1A58A5CEECCCA7379382D0B41C919BA (hashed
    /// subpacket 33) and key id 79382D0B41C919BA (unhashed subpacket 16).
    pub(crate) const OPENPGP_SIGNATURE: &str = "-----BEGIN PGP SIGNATURE-----\n\
        \n\
        iHUEABYKAB0WIQSYSV9XsaWKXO7MynN5OC0LQckZugUCawkChgAKCRB5OC0LQckZ\n\
        uu66AP9O5zk2S6PgeQVxHPMfCl33k0/pG1VrXT8drquU7Z4kfwEAg5c7YEtn2ntA\n\
        U6nZON0CLCEWU+BJ4Hrk2R4kypxgegk=\n\
        =Ome9\n\
        -----END PGP SIGNATURE-----";

    /// A real SSH signature made by `git commit -S` with `gpg.format = ssh`
    /// and an Ed25519 key whose `ssh-keygen -l` fingerprint is
    /// SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM.
    pub(crate) const SSH_SIGNATURE: &str = "-----BEGIN SSH SIGNATURE-----\n\
        U1NIU0lHAAAAAQAAADMAAAALc3NoLWVkMjU1MTkAAAAgvIOQcqLWFfSfONtFELrN8W9gsP\n\
        jAZQdHFIrkVk3B8K8AAAADZ2l0AAAAAAAAAAZzaGE1MTIAAABTAAAAC3NzaC1lZDI1NTE5\n\
        AAAAQNw37LkoT1jUE5Kbmd90GxwyTKzx8VFsgrFgK3sSY9yWzWRYwtEMS7olPZtxbkopx6\n\
        HWZ3HWaKg9o7W8vLiWwQ0=\n\
        -----END SSH SIGNATURE-----";

    const SSH_PUBLIC_KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAILyDkHKi1hX0nzjbRRC6zfFvYLD4wGUHRxSK5FZNwfCv vam";

    const SSH_FINGERPRINT: &str = "SHA256:6ETA5mcqxLoF4kKOUNva6H7SW823AcZ12RHaN/D3kKM";

    #[test]
    fn a_real_openpgp_signature_names_its_issuer_fingerprint() {
        assert_eq!(
            signing_key_of_signature(OPENPGP_SIGNATURE),
            Some((
                FeatureKind::OpenpgpKey,
                "98495F57B1A58A5CEECCCA7379382D0B41C919BA".to_string()
            ))
        );
    }

    #[test]
    fn a_real_ssh_signature_names_the_key_ssh_keygen_prints() {
        assert_eq!(
            signing_key_of_signature(SSH_SIGNATURE),
            Some((FeatureKind::SshKey, SSH_FINGERPRINT.to_string()))
        );
        assert_eq!(
            ssh_fingerprint_of_public_key(SSH_PUBLIC_KEY).as_deref(),
            Some(SSH_FINGERPRINT)
        );
        assert_eq!(
            ssh_fingerprint_of_public_key(&format!("key::{SSH_PUBLIC_KEY}")).as_deref(),
            Some(SSH_FINGERPRINT)
        );
        // A blob that names another key type is not this key.
        let mismatched = SSH_PUBLIC_KEY.replace("ssh-ed25519", "ssh-rsa");
        assert_eq!(ssh_fingerprint_of_public_key(&mismatched), None);
        assert_eq!(ssh_fingerprint_of_public_key("not a key"), None);
    }

    /// A version 4 signature packet with only an Issuer Key ID subpacket, in
    /// the old packet format, and a version 6 one with an Issuer
    /// Fingerprint, built byte by byte after RFC 9580 § 5.2.3.
    #[test]
    fn issuer_key_ids_and_v6_fingerprints_parse() {
        let key_id = [0x79, 0x38, 0x2D, 0x0B, 0x41, 0xC9, 0x19, 0xBA];
        let mut body = vec![4, 0, 22, 10, 0, 0];
        body.extend_from_slice(&[0, 10, 9, 16]);
        body.extend_from_slice(&key_id);
        body.extend_from_slice(&[0, 0, 0, 0]);
        let mut packet = vec![0x88, body.len() as u8];
        packet.extend_from_slice(&body);
        assert_eq!(
            openpgp_signature_key(signature_packet(&packet).expect("a signature packet")),
            Some("79382D0B41C919BA".to_string())
        );

        let print: Vec<u8> = (0u8..32).collect();
        let mut hashed = vec![34, 33, 6];
        hashed.extend_from_slice(&print);
        let mut body = vec![6, 0, 27, 10];
        body.extend_from_slice(&(hashed.len() as u32).to_be_bytes());
        body.extend_from_slice(&hashed);
        body.extend_from_slice(&0u32.to_be_bytes());
        let mut packet = vec![0xC2, body.len() as u8];
        packet.extend_from_slice(&body);
        let expected: String = print.iter().map(|b| format!("{b:02X}")).collect();
        assert_eq!(
            openpgp_signature_key(signature_packet(&packet).expect("a signature packet")),
            Some(expected)
        );
        // Another packet (a literal data packet, tag 11) is not a signature.
        assert_eq!(signature_packet(&[0xCB, 1, 0]), None);
        // Garbage in the armor yields nothing rather than a guess.
        assert_eq!(
            signing_key_of_signature(
                "-----BEGIN PGP SIGNATURE-----\n\nAAAA\n-----END PGP SIGNATURE-----"
            ),
            None
        );
        assert_eq!(
            signing_key_of_signature(
                "-----BEGIN SIGNED MESSAGE-----\nMIIB\n-----END SIGNED MESSAGE-----"
            ),
            None
        );
    }

    #[test]
    fn no_reply_addresses_name_their_forge_account() {
        assert_eq!(
            forge_account_of_email("12345+Zah@users.noreply.github.com"),
            Some(NoReplyAccount {
                account: "github:12345".into(),
                login: "zah".into()
            })
        );
        assert_eq!(forge_account_of_email("zah@users.noreply.github.com"), None);
        assert_eq!(
            forge_account_of_email("777-zah@users.noreply.gitlab.com").map(|a| a.account),
            Some("gitlab:777".into())
        );
        assert_eq!(
            forge_account_of_email("777-zah@users.noreply.git.example.org").map(|a| a.account),
            Some("gitlab:git.example.org:777".into())
        );
        assert_eq!(forge_account_of_email("777-zah@example.org"), None);
        assert_eq!(forge_account_of_email("x+y@users.noreply.github.com"), None);
    }

    #[test]
    fn raw_log_headers_give_each_commit_its_own_signature() {
        let signed = "a".repeat(40);
        let merge = "b".repeat(40);
        let plain = "c".repeat(40);
        let continued = OPENPGP_SIGNATURE.replace('\n', "\n ");
        let raw = format!(
            "commit {signed}\ntree {t}\nauthor A <a@x> 1 +0000\ncommitter A <a@x> 1 +0000\n\
             gpgsig {continued}\n\n    message\n    gpgsig not a header\n\n\
             commit {merge}\ntree {t}\nparent {p}\nparent {p}\nmergetag object {p}\n type commit\n \
             -----BEGIN PGP SIGNATURE-----\n -----END PGP SIGNATURE-----\n\n    merge\n\n\
             commit {plain}\ntree {t}\n\n    plain\n",
            t = "d".repeat(40),
            p = "e".repeat(40),
        );
        let headers = signature_headers(&raw);
        assert_eq!(headers.len(), 3);
        assert_eq!(headers[&signed].as_deref(), Some(OPENPGP_SIGNATURE));
        assert_eq!(headers[&merge], None);
        assert_eq!(headers[&plain], None);
        assert_eq!(
            signing_key_of_signature(headers[&signed].as_deref().expect("signed"))
                .map(|(kind, _)| kind),
            Some(FeatureKind::OpenpgpKey)
        );
    }
}
