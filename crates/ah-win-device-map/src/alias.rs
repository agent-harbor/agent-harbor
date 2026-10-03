// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Session-owned drive-letter aliases: the contract between the sandbox
//! launcher, which owns them, and the interpose shim, which asks for them.
//!
//! `specs/Sandboxing/Local-Sandboxing-on-Windows.md` § 1.2 virtualizes a
//! drive-letter alias defined inside the sandbox (`subst`, `DefineDosDevice`)
//! as an entry in the session's private device map (§ 5.8), **owned by the
//! session** — not by the process that asked — so it outlives that process
//! the way a `subst` drive does on a normal system, and disappears at
//! teardown.
//!
//! On a normal system `DefineDosDevice` is serviced by CSRSS, which creates a
//! *permanent* symbolic link in the caller's logon-session DOS device
//! directory. A sandboxed process can do neither half of that: CSRSS would
//! put the link in the **host's** map (CSRSS resolves `\??` through the
//! caller's token, never through a process device map), and a permanent
//! object needs `SeCreatePermanentPrivilege`. A temporary symbolic link lives
//! exactly as long as some handle to it, so the alias needs an owner that
//! lives as long as the session: the launcher, which already holds the
//! private directory and its drive-letter entries for that long
//! (`ah_sandbox_windows::device_map_per_process::DeviceMapHandles`). The
//! launcher runs a small broker on a named pipe; the shim's `DefineDosDevice`
//! hook sends it one [`AliasRequest`] per call and gets back the Win32 error
//! code the call must report.
//!
//! The broker also keeps a **generation counter** in a named section, bumped
//! after every change it makes. The shim classifies a path through an alias
//! by resolving the alias (§ 5.11), and caches what each letter resolves to;
//! a letter another process defines or removes later must not be classified
//! from a stale entry, so the cache is valid only for the generation it was
//! filled under.
//!
//! The wire format is deliberately tiny and dependency-free, because this
//! crate is linked into the shim (see `Cargo.toml`): a `u32` little-endian
//! length, then that many bytes of fields, each a `u32` little-endian length
//! followed by UTF-8. The reply is a single `u32` Win32 error code (`0` for
//! success).

/// Named pipe of the session's alias broker, e.g.
/// `\\.\pipe\ah-sandbox-alias-<launcher pid>-<nonce>`. Present only when the
/// session has a private device map; without one there is nowhere private to
/// put an alias, and the shim refuses the request (§ 2.1).
pub const ENV_ALIAS_BROKER_PIPE: &str = "AGENTHARBORFS_DEVICE_MAP_ALIAS_PIPE";

/// Name of the section holding the broker's generation counter (one
/// little-endian `u64`), e.g. `Local\ah-sandbox-alias-<launcher pid>-<nonce>`.
pub const ENV_ALIAS_GENERATION: &str = "AGENTHARBORFS_DEVICE_MAP_ALIAS_GENERATION";

/// `DDD_RAW_TARGET_PATH`: the target is an NT path, used as given.
pub const DDD_RAW_TARGET_PATH: u32 = 0x0000_0001;
/// `DDD_REMOVE_DEFINITION`.
pub const DDD_REMOVE_DEFINITION: u32 = 0x0000_0002;
/// `DDD_EXACT_MATCH_ON_REMOVE`.
pub const DDD_EXACT_MATCH_ON_REMOVE: u32 = 0x0000_0004;
/// `DDD_NO_BROADCAST_SYSTEM`.
pub const DDD_NO_BROADCAST_SYSTEM: u32 = 0x0000_0008;
/// `DDD_LUID_BROADCAST_DRIVE`.
pub const DDD_LUID_BROADCAST_DRIVE: u32 = 0x0000_0010;

/// Upper bound on a request frame. A drive letter plus an NT path; anything
/// near this is malformed.
pub const MAX_FRAME_BYTES: usize = 64 * 1024;

/// What the shim asks the broker to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AliasRequest {
    /// The `DefineDosDevice` flags (`DDD_*`). For a definition without
    /// `DDD_RAW_TARGET_PATH`, the shim has already made the target absolute
    /// against the caller's current directory, as `DefineDosDevice` does in
    /// the caller before it reaches CSRSS.
    pub flags: u32,
    /// The drive letter, upper case (`'X'`).
    pub letter: char,
    /// The target, or `None` (a removal of the most recent definition).
    pub target: Option<String>,
    /// Fail with `ERROR_ALREADY_EXISTS` instead of stacking when the letter
    /// is already defined in the session — the semantics of
    /// `NtCreateSymbolicLinkObject`, which the shim routes here too.
    pub exclusive: bool,
}

const REQUEST_VERSION: &str = "alias-v1";

impl AliasRequest {
    /// Encode as one length-prefixed frame.
    pub fn encode(&self) -> Vec<u8> {
        let fields: [String; 5] = [
            REQUEST_VERSION.to_string(),
            self.flags.to_string(),
            self.letter.to_string(),
            match &self.target {
                Some(t) => format!("+{t}"),
                None => "-".to_string(),
            },
            if self.exclusive { "1" } else { "0" }.to_string(),
        ];
        let mut body = Vec::new();
        for field in &fields {
            body.extend_from_slice(&(field.len() as u32).to_le_bytes());
            body.extend_from_slice(field.as_bytes());
        }
        let mut frame = Vec::with_capacity(body.len() + 4);
        frame.extend_from_slice(&(body.len() as u32).to_le_bytes());
        frame.extend_from_slice(&body);
        frame
    }

    /// Decode a frame body (without its length prefix). `None` for anything
    /// malformed — the broker answers that with `ERROR_INVALID_PARAMETER`.
    pub fn decode(body: &[u8]) -> Option<Self> {
        let mut fields = Vec::new();
        let mut rest = body;
        while !rest.is_empty() {
            let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
            let value = rest.get(4..4 + len)?;
            fields.push(std::str::from_utf8(value).ok()?.to_string());
            rest = &rest[4 + len..];
        }
        let [version, flags, letter, target, exclusive]: [String; 5] = fields.try_into().ok()?;
        if version != REQUEST_VERSION {
            return None;
        }
        let mut letters = letter.chars();
        let letter = letters.next().filter(|c| c.is_ascii_uppercase())?;
        if letters.next().is_some() {
            return None;
        }
        let target = match target.as_str() {
            "-" => None,
            t => Some(t.strip_prefix('+')?.to_string()),
        };
        Some(Self {
            flags: flags.parse().ok()?,
            letter,
            target,
            exclusive: match exclusive.as_str() {
                "0" => false,
                "1" => true,
                _ => return None,
            },
        })
    }
}

/// The drive letter of a DOS device name as `DefineDosDevice` takes it
/// (`"x:"`, with any `\??\` / `\\?\` / `\\.\` prefix and a trailing
/// separator tolerated), upper-cased; `None` for any other device name.
pub fn drive_letter_of_device_name(name: &str) -> Option<char> {
    let mut n = name;
    for prefix in [r"\??\", r"\\?\", r"\\.\"] {
        if let Some(rest) = n.strip_prefix(prefix) {
            n = rest;
            break;
        }
    }
    let n = n.trim_end_matches(['\\', '/']);
    let b = n.as_bytes();
    (b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        .then(|| (b[0] as char).to_ascii_uppercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_round_trip() {
        for request in [
            AliasRequest {
                flags: 0,
                letter: 'X',
                target: Some(r"C:\work\a b\ü".to_string()),
                exclusive: false,
            },
            AliasRequest {
                flags: DDD_REMOVE_DEFINITION,
                letter: 'Q',
                target: None,
                exclusive: false,
            },
            AliasRequest {
                flags: DDD_RAW_TARGET_PATH,
                letter: 'Z',
                target: Some(String::new()),
                exclusive: true,
            },
        ] {
            let frame = request.encode();
            let len = u32::from_le_bytes(frame[..4].try_into().unwrap()) as usize;
            assert_eq!(len, frame.len() - 4);
            assert_eq!(AliasRequest::decode(&frame[4..]), Some(request));
        }
    }

    #[test]
    fn malformed_requests_are_rejected() {
        let good = AliasRequest {
            flags: 0,
            letter: 'X',
            target: Some(r"C:\x".to_string()),
            exclusive: false,
        }
        .encode();
        // Truncated anywhere.
        for cut in 4..good.len() {
            assert_eq!(AliasRequest::decode(&good[4..cut]), None, "cut at {cut}");
        }
        // A field length that runs past the end.
        assert_eq!(AliasRequest::decode(&[0xff, 0, 0, 0, b'a']), None);
        // A lower-case or multi-character letter, an unknown version.
        let with = |version: &str, letter: &str| {
            let mut body = Vec::new();
            for f in [version, "0", letter, "-", "0"] {
                body.extend_from_slice(&(f.len() as u32).to_le_bytes());
                body.extend_from_slice(f.as_bytes());
            }
            AliasRequest::decode(&body)
        };
        assert!(with(REQUEST_VERSION, "X").is_some());
        assert_eq!(with(REQUEST_VERSION, "x"), None);
        assert_eq!(with(REQUEST_VERSION, "XY"), None);
        assert_eq!(with(REQUEST_VERSION, "1"), None);
        assert_eq!(with("alias-v0", "X"), None);
    }

    #[test]
    fn drive_letters_of_device_names() {
        assert_eq!(drive_letter_of_device_name("x:"), Some('X'));
        assert_eq!(drive_letter_of_device_name(r"\??\Z:"), Some('Z'));
        assert_eq!(drive_letter_of_device_name(r"\\?\W:\"), Some('W'));
        assert_eq!(drive_letter_of_device_name(r"\\.\Q:"), Some('Q'));
        assert_eq!(drive_letter_of_device_name("COM5"), None);
        assert_eq!(drive_letter_of_device_name(r"X:\sub"), None);
        assert_eq!(drive_letter_of_device_name("X"), None);
        assert_eq!(drive_letter_of_device_name("1:"), None);
    }
}
