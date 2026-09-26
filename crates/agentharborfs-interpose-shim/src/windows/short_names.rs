// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! 8.3 short-name resolution for the shim's path classifier — the in-sandbox
//! [`NameOracle`].
//!
//! The rule itself — which components can alias a classification root, when
//! the host is asked, what is cached — lives in the shared `ah-win-short-names`
//! crate, because the WinFsp adapter makes the same § 5.2 decisions for
//! whatever reaches the mounted volume and must resolve short spellings the
//! same way (see that crate's docs; `specs/Sandboxing/Local-Sandboxing-on-Windows.md`
//! § 5.6).  What is specific to running **inside** a sandboxed process, and
//! therefore stays here:
//!
//!  * **Never through the § 5.8 device map.**  A redirected drive letter is
//!    respelled to its pre-redirect volume-GUID name
//!    (`AGENTHARBORFS_DRIVE_VOLUME_IDENTITIES`, the § 5.10 identity), which
//!    misses the private device-map directory and resolves in `\GLOBAL??`.
//!    Asking through the map would put every lookup on the WinFsp adapter —
//!    the cost the 2026-09-23 escape census measured at ~90–95 % of all
//!    adapter operations when the classifier walked paths with
//!    `GetLongPathNameW` (`docs/AgentHarborFS-Overhead-Research-Log.md`).
//!  * **Under a hook guard.**  The Win32 calls must reach the real APIs,
//!    whatever context the classifier is called from; the shim's own hooks
//!    would otherwise re-classify the lookup and recurse.
//!  * **Logged**, as `hook=shim:short-name-lookup`, so the escape census can
//!    attribute the rare lookup that does reach the adapter.

pub(crate) use ah_win_short_names::{
    AliasCache, Lookup, NameOracle, Root, RootKind, resolve_short_names,
};
use ah_win_short_names::{strip_namespace, win32};

/// Answers [`NameOracle`] questions from the **host** volume, from inside a
/// sandboxed process.
pub(crate) struct HostOracle<'a> {
    /// Pre-redirect volume identity of each drive the launcher redirected.
    pub(crate) redirected: &'a [ah_win_device_map::DriveVolumeIdentity],
}

/// Hook name under which each lookup is logged.  The lookups reach the
/// host volume, not the adapter, whenever the drive's identity is known;
/// logging them keeps the escape census able to attribute the rare case
/// where it is not (`bench/escape_census.py`, `SHIM_CANONICALIZE_HOOKS`).
pub(crate) const LOOKUP_LOG_HOOK: &str = "shim:short-name-lookup";

impl HostOracle<'_> {
    /// The `\\?\` spelling of `path` that resolves on the host: a redirected
    /// drive letter becomes its pre-redirect volume-GUID name, which misses
    /// the process's private device-map directory and resolves in
    /// `\GLOBAL??` (`Local-Sandboxing-on-Windows.md` § 5.10).
    pub(crate) fn host_spelling(&self, path: &str) -> String {
        let bytes = path.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let letter = (bytes[0] as char).to_ascii_uppercase();
            let rest = &path[2..];
            if let Some(identity) =
                self.redirected.iter().find(|i| i.drive_letter.to_ascii_uppercase() == letter)
            {
                let guid = strip_namespace(&identity.guid_form).trim_end_matches('\\');
                if guid.to_ascii_lowercase().starts_with("volume{") && guid.ends_with('}') {
                    return format!(r"\\?\{guid}{rest}");
                }
            }
            return format!(r"\\?\{letter}:{rest}");
        }
        if let Some(unc) = path.strip_prefix(r"\\") {
            return format!(r"\\?\UNC\{unc}");
        }
        path.to_string()
    }
}

impl NameOracle for HostOracle<'_> {
    fn lookup(&self, path: &str) -> Lookup {
        use windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND;

        let query = self.host_spelling(path);
        let guard = stackable_hooks::HookGuard::new();
        let answer = win32::find_entry(&query);
        // Released before logging: the log sink writes a file, and that
        // write is none of this lookup's business.
        drop(guard);
        let (resolved, outcome) = match &answer {
            Lookup::Found { long, short } => (
                format!("{long}|{}", short.as_deref().unwrap_or("-")),
                super::log::Outcome::Ok,
            ),
            Lookup::Missing => (
                "-".to_string(),
                super::log::Outcome::Error(ERROR_FILE_NOT_FOUND),
            ),
            Lookup::Unknown => ("-".to_string(), super::log::Outcome::Error(0)),
        };
        super::log::log_hook_str(
            LOOKUP_LOG_HOOK,
            Some(&query),
            Some(&resolved),
            "lookup",
            outcome,
        );
        answer
    }

    fn same_object(&self, a: &str, b: &str) -> Option<bool> {
        let (first, second) = {
            let _guard = stackable_hooks::HookGuard::new();
            (
                win32::file_identity(&self.host_spelling(a)),
                win32::file_identity(&self.host_spelling(b)),
            )
        };
        let same = first? == second?;
        super::log::log_hook_str(
            LOOKUP_LOG_HOOK,
            Some(a),
            Some(b),
            if same {
                "same-object"
            } else {
                "different-object"
            },
            super::log::Outcome::Ok,
        );
        Some(same)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_spelling_bypasses_a_redirected_drive() {
        let ids = vec![ah_win_device_map::DriveVolumeIdentity {
            drive_letter: 'D',
            guid_form: r"\\?\Volume{0000-1111}\".to_string(),
            nt_form: r"\Device\HarddiskVolume9".to_string(),
        }];
        let oracle = HostOracle { redirected: &ids };
        assert_eq!(
            oracle.host_spelling(r"d:\ah\x"),
            r"\\?\Volume{0000-1111}\ah\x"
        );
        assert_eq!(oracle.host_spelling(r"C:\x"), r"\\?\C:\x");
        assert_eq!(
            oracle.host_spelling(r"\\srv\share\x"),
            r"\\?\UNC\srv\share\x"
        );
    }

    /// The shim's oracle and the adapter's (`DirectHostOracle`) must give the
    /// shared resolver the same answer about the same host entry — outside a
    /// sandbox nothing is redirected, so any difference would be the shim's
    /// wrapper (guard, respelling) changing the question.  Where the volume
    /// generates no 8.3 names only the long names are compared, and the test
    /// says so.
    #[test]
    fn the_in_sandbox_oracle_agrees_with_the_direct_one_on_a_real_volume() {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(|l| std::path::PathBuf::from(l).join("Temp"))
            .unwrap_or_else(std::env::temp_dir);
        let scratch = base.join(format!(
            "ah-shim-short-name-agree-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        let long = scratch.join("a-long-directory-name-for-8dot3");
        if std::fs::create_dir_all(&long).is_err() {
            return;
        }
        let long_str = long.to_string_lossy().to_string();
        let parent = long_str.rsplit_once('\\').map(|(p, _)| p.to_string()).unwrap_or_default();
        let direct = win32::DirectHostOracle.lookup(&long_str);
        let shim = HostOracle { redirected: &[] }.lookup(&long_str);
        let _ = std::fs::remove_dir_all(&scratch);
        assert_eq!(direct, shim, "both oracles ask the same host question");
        match shim {
            Lookup::Found { long: name, short } => {
                assert_eq!(name, "a-long-directory-name-for-8dot3");
                if short.is_none() {
                    #[allow(clippy::disallowed_methods)] // test-only skip diagnostic
                    {
                        eprintln!(
                            "[skip] {parent} generates no 8.3 names; compared long names only"
                        );
                    }
                }
            }
            other => panic!("{long_str} exists, the oracle said {other:?}"),
        }
    }
}
