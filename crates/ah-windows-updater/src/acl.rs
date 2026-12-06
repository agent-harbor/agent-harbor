// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The private directory's ACL: the description it is created from, and the
//! check of what Windows reports afterwards.
//!
//! bpp-windows-updater-question.md §3.8: `%LOCALAPPDATA%\Agent
//! Harbor\updates\<128-bit random>\`, created with a protected ACL, not
//! inherited, granting only the user, `SYSTEM` (`S-1-5-18`) and
//! Administrators (`S-1-5-32-544`) — install.ps1's `Set-AhOwnerOnlyAcl`, for
//! the same reasons (the Windows Installer service, as `SYSTEM`, opens the
//! package from its source path; an over-the-shoulder elevation runs as an
//! administrator account). The helper refuses a directory whose ACL or owner
//! is not the one it set.
//! <https://learn.microsoft.com/windows/win32/secauthz/security-descriptor-string-format>

/// `SYSTEM`.
pub const SYSTEM_SID: &str = "S-1-5-18";
/// `BUILTIN\Administrators`.
pub const ADMINISTRATORS_SID: &str = "S-1-5-32-544";
/// `FILE_ALL_ACCESS` (FullControl; SDDL `FA`).
pub const FILE_ALL_ACCESS: u32 = 0x001F_01FF;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`.
pub const INHERIT_TO_CHILDREN: u8 = 0x03;
/// `ACCESS_ALLOWED_ACE_TYPE`.
pub const ACCESS_ALLOWED: u8 = 0;

fn is_sid(s: &str) -> bool {
    s.strip_prefix("S-1-").is_some_and(|r| {
        !r.is_empty()
            && r.split('-').all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
    })
}

/// The SDDL the directory is created with: owner the user; a protected
/// DACL (`P`) of three FullControl ACEs inherited by files and
/// subdirectories (`OICI`).
pub fn private_dir_sddl(user_sid: &str) -> Result<String, String> {
    if !is_sid(user_sid) {
        return Err(format!("{user_sid:?} is not a SID"));
    }
    Ok(format!(
        "O:{user_sid}D:P(A;OICI;FA;;;{user_sid})(A;OICI;FA;;;{SYSTEM_SID})(A;OICI;FA;;;{ADMINISTRATORS_SID})"
    ))
}

/// One ACE as Windows reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AceFacts {
    pub ace_type: u8,
    pub flags: u8,
    pub mask: u32,
    pub sid: String,
}

/// Checks the owner and DACL Windows reports for the private directory:
/// owned by the user, protected from inheritance, and exactly one
/// FullControl allow ACE, inherited by children and not itself inherited,
/// for each of the user, `SYSTEM` and Administrators.
pub fn verify_private_acl(
    owner_sid: &str,
    user_sid: &str,
    dacl_protected: bool,
    aces: &[AceFacts],
) -> Result<(), String> {
    if owner_sid != user_sid {
        return Err(format!(
            "is owned by {owner_sid}, not by the user {user_sid}"
        ));
    }
    if !dacl_protected {
        return Err("inherits permissions from its parent".to_string());
    }
    let mut expected: Vec<&str> = vec![user_sid, SYSTEM_SID, ADMINISTRATORS_SID];
    expected.dedup();
    expected.sort_unstable();
    expected.dedup();
    let mut seen: Vec<&str> = Vec::new();
    for ace in aces {
        if ace.ace_type != ACCESS_ALLOWED
            || ace.flags != INHERIT_TO_CHILDREN
            || ace.mask != FILE_ALL_ACCESS
            || !expected.contains(&ace.sid.as_str())
            || seen.contains(&ace.sid.as_str())
        {
            return Err(format!(
                "has an unexpected entry (type {}, flags {:#x}, rights {:#x}, {})",
                ace.ace_type, ace.flags, ace.mask, ace.sid
            ));
        }
        seen.push(&ace.sid);
    }
    if seen.len() != expected.len() {
        return Err("does not grant the user, SYSTEM and Administrators".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const USER: &str = "S-1-5-21-1-2-3-1001";

    fn ace(sid: &str) -> AceFacts {
        AceFacts {
            ace_type: ACCESS_ALLOWED,
            flags: INHERIT_TO_CHILDREN,
            mask: FILE_ALL_ACCESS,
            sid: sid.into(),
        }
    }

    #[test]
    fn sddl_names_the_three_principals() {
        assert_eq!(
            private_dir_sddl(USER).unwrap(),
            "O:S-1-5-21-1-2-3-1001D:P(A;OICI;FA;;;S-1-5-21-1-2-3-1001)(A;OICI;FA;;;S-1-5-18)(A;OICI;FA;;;S-1-5-32-544)"
        );
        assert!(private_dir_sddl("S-1-5-21-1)(A;;FA;;;WD").is_err());
        assert!(private_dir_sddl("").is_err());
    }

    #[test]
    fn the_expected_acl_passes_in_any_order() {
        let aces = [ace(SYSTEM_SID), ace(USER), ace(ADMINISTRATORS_SID)];
        assert_eq!(verify_private_acl(USER, USER, true, &aces), Ok(()));
    }

    #[test]
    fn every_deviation_is_refused() {
        let good = vec![ace(USER), ace(SYSTEM_SID), ace(ADMINISTRATORS_SID)];
        assert!(verify_private_acl(ADMINISTRATORS_SID, USER, true, &good).is_err());
        assert!(verify_private_acl(USER, USER, false, &good).is_err());
        assert!(verify_private_acl(USER, USER, true, &good[..2]).is_err());
        let mut extra = good.clone();
        extra.push(ace("S-1-1-0"));
        assert!(verify_private_acl(USER, USER, true, &extra).is_err());
        let mut dup = good.clone();
        dup.push(ace(USER));
        assert!(verify_private_acl(USER, USER, true, &dup).is_err());
        for change in 0..4 {
            let mut bad = good.clone();
            match change {
                0 => bad[0].ace_type = 1,
                1 => bad[0].flags = INHERIT_TO_CHILDREN | 0x10,
                2 => bad[0].mask = 0x0012_0089,
                _ => bad[0].flags = 0,
            }
            assert!(
                verify_private_acl(USER, USER, true, &bad).is_err(),
                "{change}"
            );
        }
    }
}
