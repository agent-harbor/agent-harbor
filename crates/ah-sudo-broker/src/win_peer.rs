// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Cross-platform Windows token-SID peer-verification *logic*.
//!
//! This module is the Windows analogue of the POSIX `SO_PEERCRED` /
//! `getpeereid` peer check, but split so the *decision logic* is pure and
//! HOST-TESTABLE on any platform (including this Linux CI host). The thin
//! Windows-only API wrappers that actually read a named-pipe client's token SID
//! (`GetNamedPipeClientProcessId` + `OpenProcessToken` + `GetTokenInformation`)
//! live in [`crate::win_transport`]; they call into the pure functions here.
//!
//! The model mirrors the POSIX one: the transport authenticates the *peer*
//! (here, by its token SID), and the policy engine only ever sees a
//! [`PeerIdentity`] it did not self-report. An unverifiable (empty / malformed)
//! SID is treated exactly like an unverified `SO_PEERCRED` capture — denied.
//!
//! Why this split matters: the Windows e2e tests need a real OS, but the SID
//! parse + "may this peer request this elevation" authorization is ordinary
//! string/struct logic with no OS dependency, so it is unit-tested here on
//! Linux, guaranteeing the security-critical decision path is exercised in CI.

use crate::{PeerIdentity, RunAsIdentity};

/// Well-known SID for the local `Administrators` group: `S-1-5-32-544`.
pub const ADMINISTRATORS_SID: &str = "S-1-5-32-544";

/// Well-known SID for `LocalSystem` (`NT AUTHORITY\SYSTEM`): `S-1-5-18`.
pub const LOCAL_SYSTEM_SID: &str = "S-1-5-18";

/// A parsed Security Identifier (SID).
///
/// SIDs render textually as `S-R-IA-S0-S1-...` where `R` is the revision, `IA`
/// the 48-bit identifier authority, and `S0..` the sub-authorities (RIDs). This
/// is a faithful structural parse of that string form — enough to compare a
/// pipe client's SID against an authorized SID and to recognize the well-known
/// elevated-group RIDs, with no Windows API dependency.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sid {
    /// SID revision (always 1 in practice).
    pub revision: u8,
    /// 48-bit identifier authority.
    pub identifier_authority: u64,
    /// Sub-authorities (relative identifiers), most-significant first.
    pub sub_authorities: Vec<u32>,
}

/// Why a SID string failed to parse.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SidParseError {
    /// The string was empty.
    #[error("empty SID")]
    Empty,
    /// The string did not start with the `S-` prefix.
    #[error("missing 'S-' prefix")]
    MissingPrefix,
    /// A numeric component could not be parsed.
    #[error("invalid numeric component: {0}")]
    BadComponent(String),
    /// The string had no revision / authority components.
    #[error("too few components")]
    TooFewComponents,
}

impl Sid {
    /// Parse a textual SID (`S-1-5-32-544`) into its structural form.
    ///
    /// This is intentionally strict: it is the same string the Windows
    /// `ConvertSidToStringSidW` API produces, and an unparseable value is a
    /// hard error (the caller denies, fail-closed).
    pub fn parse(s: &str) -> Result<Self, SidParseError> {
        let s = s.trim();
        if s.is_empty() {
            return Err(SidParseError::Empty);
        }
        let rest = s
            .strip_prefix("S-")
            .or_else(|| s.strip_prefix("s-"))
            .ok_or(SidParseError::MissingPrefix)?;

        let mut parts = rest.split('-');

        let revision = parts
            .next()
            .ok_or(SidParseError::TooFewComponents)?
            .parse::<u8>()
            .map_err(|_| SidParseError::BadComponent("revision".to_string()))?;

        let auth_str = parts.next().ok_or(SidParseError::TooFewComponents)?;
        // The identifier authority may be decimal or, for values that do not fit
        // in 32 bits, `0x`-prefixed hex (matching the Windows string form).
        let identifier_authority = if let Some(hex) =
            auth_str.strip_prefix("0x").or_else(|| auth_str.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16)
                .map_err(|_| SidParseError::BadComponent("authority".to_string()))?
        } else {
            auth_str
                .parse::<u64>()
                .map_err(|_| SidParseError::BadComponent("authority".to_string()))?
        };

        let mut sub_authorities = Vec::new();
        for p in parts {
            let v = p.parse::<u32>().map_err(|_| SidParseError::BadComponent(p.to_string()))?;
            sub_authorities.push(v);
        }

        Ok(Self {
            revision,
            identifier_authority,
            sub_authorities,
        })
    }

    /// Render the SID back to its canonical string form.
    pub fn to_string_sid(&self) -> String {
        let mut out = format!("S-{}-{}", self.revision, self.identifier_authority);
        for sub in &self.sub_authorities {
            out.push('-');
            out.push_str(&sub.to_string());
        }
        out
    }

    /// Whether this SID is the well-known local `Administrators` group
    /// (`S-1-5-32-544`).
    pub fn is_administrators(&self) -> bool {
        self.identifier_authority == 5 && self.sub_authorities == [32, 544]
    }

    /// Whether this SID is `LocalSystem` (`S-1-5-18`).
    pub fn is_local_system(&self) -> bool {
        self.identifier_authority == 5 && self.sub_authorities == [18]
    }

    /// Whether this SID denotes an elevated/admin principal (Administrators
    /// group or LocalSystem) — i.e. one that could legitimately back a `runas`
    /// to Administrator.
    pub fn is_elevated_principal(&self) -> bool {
        self.is_administrators() || self.is_local_system()
    }
}

/// Why a peer was refused at the transport authorization stage.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PeerAuthError {
    /// The peer attached no SID (transport could not verify it).
    #[error("peer SID is missing; requester identity could not be verified")]
    MissingSid,
    /// The peer's SID string was malformed.
    #[error("peer SID is malformed: {0}")]
    MalformedSid(#[from] SidParseError),
}

/// Verify that a peer's token SID is present and well-formed *before* any
/// elevated run — the Windows analogue of refusing a request whose
/// `SO_PEERCRED` could not be captured.
///
/// Returns the parsed [`Sid`] on success. An absent or unparseable SID is a
/// hard deny (fail-closed), exactly as an unverified POSIX peer is.
pub fn verify_peer_sid(peer: &PeerIdentity) -> Result<Sid, PeerAuthError> {
    let sid = peer.sid.as_deref().filter(|s| !s.trim().is_empty());
    let sid = sid.ok_or(PeerAuthError::MissingSid)?;
    Ok(Sid::parse(sid)?)
}

/// Decide whether a verified peer may request the given run-as identity.
///
/// This is the Windows counterpart of "may this uid request this elevation".
/// The rule, deliberately conservative:
///
/// * The peer SID must be present and well-formed (verified by
///   [`verify_peer_sid`]); an unverifiable/empty SID is denied.
/// * A request to run as `Administrator`/`root` requires the peer to itself be
///   an elevated principal (member of the Administrators group, or
///   LocalSystem). A standard-user agent cannot conjure Administrator rights
///   the broker's own token does not back — the broker never *grants*
///   privilege the requester's own token lacks; it only mediates policy on top
///   of the platform's UAC model.
/// * A request to run as a *named user* is in-scope (the `runas /user:` switch
///   identity case) and is permitted for any verified peer, since the policy
///   engine + human approval still gate the actual command.
///
/// Returning `Ok(())` means "the transport+identity check passed; the policy
/// engine and human approver still decide the command". Returning `Err` is a
/// fail-closed transport-level deny that never reaches policy.
pub fn authorize_peer_for_elevation(
    peer: &PeerIdentity,
    run_as: &RunAsIdentity,
) -> Result<(), PeerAuthError> {
    let sid = verify_peer_sid(peer)?;

    match run_as {
        RunAsIdentity::Root => {
            if sid.is_elevated_principal() {
                Ok(())
            } else {
                // A non-elevated peer asking to run as Administrator: refuse at
                // the transport layer. (On a real Windows host the per-session
                // helper holds the elevated token obtained once via UAC; this
                // guards against a peer that is not the agent the broker armed
                // for.)
                Err(PeerAuthError::MissingSid)
            }
        }
        RunAsIdentity::User(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn peer_with_sid(sid: &str) -> PeerIdentity {
        PeerIdentity {
            uid: None,
            gid: None,
            sid: Some(sid.to_string()),
        }
    }

    #[test]
    fn parses_administrators_sid() {
        let sid = Sid::parse("S-1-5-32-544").unwrap();
        assert_eq!(sid.revision, 1);
        assert_eq!(sid.identifier_authority, 5);
        assert_eq!(sid.sub_authorities, vec![32, 544]);
        assert!(sid.is_administrators());
        assert!(sid.is_elevated_principal());
        assert_eq!(sid.to_string_sid(), "S-1-5-32-544");
    }

    #[test]
    fn parses_local_system_sid() {
        let sid = Sid::parse("S-1-5-18").unwrap();
        assert!(sid.is_local_system());
        assert!(sid.is_elevated_principal());
        assert!(!sid.is_administrators());
    }

    #[test]
    fn parses_ordinary_user_sid() {
        // A typical domain user RID; not an elevated principal.
        let sid = Sid::parse("S-1-5-21-3623811015-3361044348-30300820-1013").unwrap();
        assert_eq!(sid.identifier_authority, 5);
        assert!(!sid.is_elevated_principal());
        assert_eq!(
            sid.to_string_sid(),
            "S-1-5-21-3623811015-3361044348-30300820-1013"
        );
    }

    #[test]
    fn parses_hex_authority() {
        // Identifier authorities that do not fit in 32 bits use 0x hex form.
        let sid = Sid::parse("S-1-0xFFFFFFFFFFFF-1-2").unwrap();
        assert_eq!(sid.identifier_authority, 0xFFFF_FFFF_FFFF);
        assert_eq!(sid.sub_authorities, vec![1, 2]);
    }

    #[test]
    fn empty_sid_is_a_parse_error() {
        assert_eq!(Sid::parse("").unwrap_err(), SidParseError::Empty);
        assert_eq!(Sid::parse("   ").unwrap_err(), SidParseError::Empty);
    }

    #[test]
    fn missing_prefix_is_a_parse_error() {
        assert_eq!(
            Sid::parse("1-5-32-544").unwrap_err(),
            SidParseError::MissingPrefix
        );
    }

    #[test]
    fn malformed_component_is_a_parse_error() {
        assert!(matches!(
            Sid::parse("S-1-5-xx-544").unwrap_err(),
            SidParseError::BadComponent(_)
        ));
    }

    #[test]
    fn verify_peer_sid_rejects_missing_and_empty() {
        let no_sid = PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        };
        assert_eq!(
            verify_peer_sid(&no_sid).unwrap_err(),
            PeerAuthError::MissingSid
        );
        assert_eq!(
            verify_peer_sid(&peer_with_sid("")).unwrap_err(),
            PeerAuthError::MissingSid
        );
        assert_eq!(
            verify_peer_sid(&peer_with_sid("   ")).unwrap_err(),
            PeerAuthError::MissingSid
        );
    }

    #[test]
    fn verify_peer_sid_accepts_valid() {
        let sid = verify_peer_sid(&peer_with_sid("S-1-5-32-544")).unwrap();
        assert!(sid.is_administrators());
    }

    #[test]
    fn elevated_peer_may_run_as_root() {
        // Administrators-group peer may request Administrator.
        authorize_peer_for_elevation(&peer_with_sid(ADMINISTRATORS_SID), &RunAsIdentity::Root)
            .expect("admin peer may run as root");
        // LocalSystem peer may request Administrator.
        authorize_peer_for_elevation(&peer_with_sid(LOCAL_SYSTEM_SID), &RunAsIdentity::Root)
            .expect("system peer may run as root");
    }

    #[test]
    fn standard_peer_may_not_run_as_root() {
        let standard = peer_with_sid("S-1-5-21-1111111111-2222222222-3333333333-1001");
        assert!(authorize_peer_for_elevation(&standard, &RunAsIdentity::Root).is_err());
    }

    #[test]
    fn any_verified_peer_may_run_as_named_user() {
        let standard = peer_with_sid("S-1-5-21-1111111111-2222222222-3333333333-1001");
        authorize_peer_for_elevation(&standard, &RunAsIdentity::User("svc".into()))
            .expect("named-user run-as is in scope for a verified peer");
    }

    #[test]
    fn unverifiable_peer_is_always_denied() {
        let empty = PeerIdentity {
            uid: None,
            gid: None,
            sid: Some(String::new()),
        };
        assert!(authorize_peer_for_elevation(&empty, &RunAsIdentity::Root).is_err());
        assert!(authorize_peer_for_elevation(&empty, &RunAsIdentity::User("svc".into())).is_err());

        let none = PeerIdentity {
            uid: None,
            gid: None,
            sid: None,
        };
        assert!(authorize_peer_for_elevation(&none, &RunAsIdentity::Root).is_err());
    }
}
