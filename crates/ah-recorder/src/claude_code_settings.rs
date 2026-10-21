// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The settings documents Claude Code merges, enumerated **once**.
//!
//! Two parts of Agent Harbor have to ask what an administrator or an
//! operator put in a Claude Code settings file, and they ask different
//! questions of the same documents:
//!
//! * `ah_agents::claude_code::session_verify` asks whether `env` **routes
//!   `claude` somewhere else** (an endpoint, a provider, a proxy), because a
//!   redirected `claude` cannot be verified;
//! * [`crate::agent_shell`] asks whether `env` **pins the agent's shell**,
//!   because a pinned shell is one Agent Harbor's exec-time veto may not be
//!   loaded into (`specs/Agent-Safety-Prompts.md` § "Coverage gaps").
//!
//! The *question* differs; the list of documents and the rules for reading
//! them do not. They live here so the two can never drift — a thinner second
//! copy of this enumeration is exactly how a source goes missing and a hole
//! reopens.
//!
//! # The sources, read out of the 2.1.272 bundle
//!
//! | Claude Code's name | What it reads |
//! | --- | --- |
//! | `policySettings` (`Pm`/`Rp`/`to`) | `<managed dir>/managed-settings.json`, then **every** `*.json` in `<managed dir>/managed-settings.d`, sorted, files or symlinks, dotfiles skipped (`k2t`) |
//! | macOS MDM | `/Library/Managed Preferences/com.anthropic.claudecode.plist` and the same file in each per-user directory |
//! | `userSettings` (`zAe`/`x2t`/`Nm`) | `<CLAUDE_CONFIG_DIR or $HOME/.claude>/settings.json`, or `cowork_settings.json` under `CLAUDE_CODE_USE_COWORK_PLUGINS` |
//! | `projectSettings` | `<cwd>/.claude/settings.json` — the agent's **cwd**, not a workspace root someone else computed |
//! | `localSettings` | `<git root, else cwd>/.claude/settings.local.json`, plus (`ame`) a second `<cwd>/.claude/settings.local.json` when the git root differs from the cwd |
//! | `flagSettings` | `--settings`, a file path or inline JSON |
//!
//! # Fail closed, everywhere
//!
//! A source that *exists* but cannot be read, listed, parsed or converted is
//! reported as carrying what the caller is looking for. "I could not look"
//! is never "nothing is there": both callers use the answer to decide
//! whether to do something that is only safe when nothing is there.
//!
//! # Keeping this honest against a future Claude Code
//!
//! `crates/ah-recorder/tests/claude_code_settings_sources.rs` reads the
//! **installed, version-pinned** `claude` binary and fails when a marker of
//! any source above is no longer in it. That catches a renamed or removed
//! source; an *added* one still needs a person to read the changelog, which
//! is why the table above cites the bundle's own function names.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Claude Code's MDM preference domain, as a plist file name.
pub const MANAGED_PREFERENCES_FILE: &str = "com.anthropic.claudecode.plist";

/// The directory macOS MDM delivers managed preferences into.
pub const MANAGED_PREFERENCES_DIR: &str = "/Library/Managed Preferences";

/// The drop-in directory merged into the managed source.
pub const MANAGED_DROP_IN_DIR: &str = "managed-settings.d";

/// The managed settings document itself.
pub const MANAGED_SETTINGS_FILE: &str = "managed-settings.json";

/// The user settings file (`mM.default`).
pub const USER_SETTINGS_FILE: &str = "settings.json";

/// The user settings file under [`COWORK_PLUGINS_ENV`] (`mM.cowork`).
pub const COWORK_USER_SETTINGS_FILE: &str = "cowork_settings.json";

/// Switches the user settings file to [`COWORK_USER_SETTINGS_FILE`] (`Nm`).
pub const COWORK_PLUGINS_ENV: &str = "CLAUDE_CODE_USE_COWORK_PLUGINS";

/// Relocates the user settings directory.
pub const CLAUDE_CONFIG_DIR_ENV: &str = "CLAUDE_CONFIG_DIR";

/// One settings document, or one place several of them live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsSource {
    /// A JSON document.
    Json(PathBuf),
    /// A directory whose `*.json` entries are each a JSON document. The
    /// directory itself is a source: one that exists and cannot be listed
    /// hides however many documents it holds.
    JsonDropIns(PathBuf),
    /// A preference-domain plist, read by converting it with `plutil`.
    PreferenceDomain(PathBuf),
    /// A directory whose immediate subdirectories each hold
    /// [`MANAGED_PREFERENCES_FILE`] (macOS's per-user managed preferences).
    PreferenceDomainsUnder(PathBuf),
    /// A document given inline rather than by path (`--settings '{…}'`).
    Inline {
        /// What to call it in a message, since it has no path.
        label: String,
        /// The document itself.
        text: String,
    },
}

/// A source that carries what the caller was looking for, or that could not
/// be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFinding {
    /// The document (or the directory, when that is what could not be read).
    pub source: PathBuf,
    /// What was found, or why the source could not be read.
    pub reason: String,
}

/// What the JSON document `text` carries of what `wanted` accepts, as a
/// phrase — or `None` when it carries none of it.
///
/// A document that is not a JSON object is reported rather than ignored: an
/// unknown shape is not an absence.
#[must_use]
pub fn document_env_keys(text: &str, wanted: &dyn Fn(&str) -> bool) -> Option<String> {
    let Ok(serde_json::Value::Object(settings)) = serde_json::from_str::<serde_json::Value>(text)
    else {
        return Some("cannot be read as a JSON object".to_string());
    };
    let mut keys: Vec<&str> = settings
        .get("env")
        .and_then(serde_json::Value::as_object)
        .map(|env| env.keys().map(String::as_str).filter(|key| wanted(key)).collect())
        .unwrap_or_default();
    if keys.is_empty() {
        return None;
    }
    keys.sort_unstable();
    Some(format!("set {} in env", keys.join(", ")))
}

/// The first of `sources`, in order, whose `env` block carries a key
/// `wanted` accepts — or that exists and cannot be read.
#[must_use]
pub fn find_env_key(
    sources: &[SettingsSource],
    wanted: &dyn Fn(&str) -> bool,
) -> Option<SettingsFinding> {
    for source in sources {
        if let Some(found) = search_source(source, wanted) {
            return Some(found);
        }
    }
    None
}

fn search_source(
    source: &SettingsSource,
    wanted: &dyn Fn(&str) -> bool,
) -> Option<SettingsFinding> {
    match source {
        SettingsSource::Json(path) => search_json(path, wanted),
        SettingsSource::JsonDropIns(dir) => {
            let entries = match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                // A directory that is not there holds nothing; one that is
                // there and cannot be listed hides everything in it.
                Err(_) if !dir.exists() => return None,
                Err(_) => {
                    return Some(SettingsFinding {
                        source: dir.clone(),
                        reason: "cannot be listed".to_string(),
                    });
                }
            };
            // Claude Code's own filter (`k2t`): a file or a symlink whose
            // name ends in `.json` and does not start with a dot, taken in
            // sorted order.
            let mut found: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|entry| {
                    entry
                        .file_type()
                        .map(|kind| kind.is_file() || kind.is_symlink())
                        .unwrap_or(false)
                })
                .map(|entry| entry.path())
                .filter(|path| {
                    path.file_name()
                        .map(|name| {
                            let name = name.to_string_lossy();
                            name.ends_with(".json") && !name.starts_with('.')
                        })
                        .unwrap_or(false)
                })
                .collect();
            found.sort();
            found.iter().find_map(|path| search_json(path, wanted))
        }
        SettingsSource::PreferenceDomain(plist) => search_preference_domain(plist, wanted),
        SettingsSource::PreferenceDomainsUnder(dir) => {
            let entries = match std::fs::read_dir(dir) {
                Ok(entries) => entries,
                Err(_) if !dir.exists() => return None,
                Err(_) => {
                    return Some(SettingsFinding {
                        source: dir.clone(),
                        reason: "cannot be listed".to_string(),
                    });
                }
            };
            let mut per_user: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|entry| entry.path().join(MANAGED_PREFERENCES_FILE))
                .collect();
            per_user.sort();
            per_user.iter().find_map(|plist| search_preference_domain(plist, wanted))
        }
        SettingsSource::Inline { label, text } => {
            document_env_keys(text, wanted).map(|reason| SettingsFinding {
                source: PathBuf::from(label),
                reason,
            })
        }
    }
}

fn search_json(path: &Path, wanted: &dyn Fn(&str) -> bool) -> Option<SettingsFinding> {
    if !path.exists() {
        return None;
    }
    let reason = match std::fs::read_to_string(path) {
        Ok(text) => document_env_keys(&text, wanted),
        Err(err) => Some(format!("cannot be read ({err})")),
    };
    reason.map(|reason| SettingsFinding {
        source: path.to_path_buf(),
        reason,
    })
}

fn search_preference_domain(
    plist: &Path,
    wanted: &dyn Fn(&str) -> bool,
) -> Option<SettingsFinding> {
    if !plist.is_file() {
        return None;
    }
    let converted = std::process::Command::new("plutil")
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output();
    let reason = match converted {
        Ok(output) if output.status.success() => {
            document_env_keys(&String::from_utf8_lossy(&output.stdout), wanted)
        }
        _ => Some("cannot be converted with plutil to be checked".to_string()),
    };
    reason.map(|reason| SettingsFinding {
        source: plist.to_path_buf(),
        reason,
    })
}

/// Where administrator-managed settings live on this platform (`Rp`), plus
/// the second Windows location Agent Harbor has always also checked.
#[must_use]
pub fn managed_settings_dirs() -> Vec<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        vec![PathBuf::from("/Library/Application Support/ClaudeCode")]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        vec![PathBuf::from("/etc/claude-code")]
    }
    #[cfg(windows)]
    {
        vec![
            PathBuf::from(r"C:\Program Files\ClaudeCode"),
            PathBuf::from(r"C:\ProgramData\ClaudeCode"),
        ]
    }
}

/// The macOS managed-preferences directory, when this platform has one.
#[must_use]
pub fn managed_preferences_dir() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        Some(PathBuf::from(MANAGED_PREFERENCES_DIR))
    }
    #[cfg(not(target_os = "macos"))]
    {
        None
    }
}

/// Every administrator-managed source: the managed document and its drop-in
/// directory under each of `dirs`, then the MDM domain plist at the top of
/// `preferences` and in each of its per-user directories.
#[must_use]
pub fn managed_sources(dirs: &[PathBuf], preferences: Option<&Path>) -> Vec<SettingsSource> {
    let mut sources = Vec::new();
    for dir in dirs {
        sources.push(SettingsSource::Json(dir.join(MANAGED_SETTINGS_FILE)));
        sources.push(SettingsSource::JsonDropIns(dir.join(MANAGED_DROP_IN_DIR)));
    }
    if let Some(preferences) = preferences {
        sources.push(SettingsSource::PreferenceDomain(
            preferences.join(MANAGED_PREFERENCES_FILE),
        ));
        sources.push(SettingsSource::PreferenceDomainsUnder(
            preferences.to_path_buf(),
        ));
    }
    sources
}

/// The user settings document, under `CLAUDE_CONFIG_DIR` or `$HOME/.claude`,
/// named [`USER_SETTINGS_FILE`] or [`COWORK_USER_SETTINGS_FILE`] exactly as
/// Claude Code's `Nm` names it.
#[must_use]
pub fn user_source(env: &dyn Fn(&str) -> Option<OsString>) -> Option<SettingsSource> {
    let dir = env(CLAUDE_CONFIG_DIR_ENV)
        .map(PathBuf::from)
        .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".claude")))?;
    let cowork = env(COWORK_PLUGINS_ENV).is_some_and(|value| !value.is_empty());
    let file = if cowork {
        COWORK_USER_SETTINGS_FILE
    } else {
        USER_SETTINGS_FILE
    };
    Some(SettingsSource::Json(dir.join(file)))
}

/// `.claude/settings.json` and `.claude/settings.local.json` under each of
/// `roots`.
///
/// Claude Code roots the first at the agent's **cwd** and the second at the
/// git root (falling back to the cwd), and `ame` adds a second cwd-rooted
/// local file when those differ — so passing every root the session could
/// present ([`project_roots`]) covers all three in every combination.
#[must_use]
pub fn project_sources(roots: &[PathBuf]) -> Vec<SettingsSource> {
    let mut sources = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for root in roots {
        for file in [USER_SETTINGS_FILE, "settings.local.json"] {
            let path = root.join(".claude").join(file);
            if seen.insert(path.clone()) {
                sources.push(SettingsSource::Json(path));
            }
        }
    }
    sources
}

/// Every directory a project settings file could be rooted at for this
/// session: the agent's cwd, the workspace root, and the enclosing git
/// working tree of each.
///
/// The two are not the same thing. `ah agent record --repo <dir>` run from
/// somewhere else gives the recorder a workspace root that is not the
/// agent's cwd, and Claude Code reads `projectSettings` from the **cwd**.
#[must_use]
pub fn project_roots(cwd: Option<&Path>, workspace_root: Option<&Path>) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let push = |path: PathBuf, roots: &mut Vec<PathBuf>| {
        let path = path.canonicalize().unwrap_or(path);
        if !roots.contains(&path) {
            roots.push(path);
        }
    };
    for base in [cwd, workspace_root].into_iter().flatten() {
        push(base.to_path_buf(), &mut roots);
        if let Some(git_root) = enclosing_git_root(base) {
            push(git_root, &mut roots);
        }
    }
    roots
}

/// The nearest ancestor of `from` (inclusive) holding a `.git` entry, the
/// way Claude Code's own git-root resolution lands on one.
fn enclosing_git_root(from: &Path) -> Option<PathBuf> {
    from.ancestors().find(|dir| dir.join(".git").exists()).map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wants_shell(key: &str) -> bool {
        key == "CLAUDE_CODE_SHELL"
    }

    /// Every way a document can carry — or fail to answer — the question.
    #[test]
    fn a_document_that_cannot_be_read_is_not_a_document_that_says_nothing() {
        assert_eq!(
            document_env_keys(r#"{"env":{"FOO":"1"}}"#, &wants_shell),
            None
        );
        assert_eq!(document_env_keys("{}", &wants_shell), None);
        assert_eq!(
            document_env_keys(r#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#, &wants_shell),
            Some("set CLAUDE_CODE_SHELL in env".to_string())
        );
        // Not an object: unknown content fails closed.
        for unknown in ["not json", "[]", "3"] {
            assert!(
                document_env_keys(unknown, &wants_shell).is_some(),
                "{unknown} must not read as an absence"
            );
        }
    }

    /// The drop-in directory is a source of its own: its `*.json` entries
    /// are read in sorted order, dotfiles are skipped exactly as `k2t`
    /// skips them, and a directory that exists but cannot be listed is
    /// reported rather than passed over.
    #[test]
    fn the_drop_in_directory_is_read_the_way_claude_code_reads_it() {
        let dir = tempfile::tempdir().expect("tempdir");
        let drop_ins = dir.path().join(MANAGED_DROP_IN_DIR);
        std::fs::create_dir_all(&drop_ins).expect("mkdir");
        let source = [SettingsSource::JsonDropIns(drop_ins.clone())];

        // Empty, then entries that must be ignored: a dotfile, and a file
        // that is not `.json`.
        assert_eq!(find_env_key(&source, &wants_shell), None);
        std::fs::write(
            drop_ins.join(".hidden.json"),
            br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        std::fs::write(
            drop_ins.join("notes.txt"),
            br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        assert_eq!(
            find_env_key(&source, &wants_shell),
            None,
            "a dotfile and a non-json file are not drop-ins"
        );

        // A real drop-in is found, and named.
        let pin = drop_ins.join("10-shell.json");
        std::fs::write(&pin, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#).expect("write");
        assert_eq!(
            find_env_key(&source, &wants_shell),
            Some(SettingsFinding {
                source: pin,
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            })
        );

        // A directory that is not there holds nothing — distinct from one
        // that is there and cannot be listed.
        let missing = dir.path().join("absent.d");
        assert_eq!(
            find_env_key(&[SettingsSource::JsonDropIns(missing)], &wants_shell),
            None
        );
    }

    /// A drop-in directory that exists and **cannot be listed** hides
    /// however many documents it holds, so it is reported rather than
    /// passed over. This is the fail-closed rule on the one source that is
    /// a directory rather than a file.
    #[cfg(unix)]
    #[test]
    fn a_drop_in_directory_that_cannot_be_listed_is_reported() {
        use std::os::unix::fs::PermissionsExt as _;
        // SAFETY: `geteuid` has no preconditions. Root can list a mode-000
        // directory, so this case cannot be produced as root — and the
        // suite must not run as root anyway (defence layer 5).
        assert_ne!(
            unsafe { libc::geteuid() },
            0,
            "this test cannot be produced as root, and the suite must not run as root"
        );
        let dir = tempfile::tempdir().expect("tempdir");
        let sealed = dir.path().join(MANAGED_DROP_IN_DIR);
        std::fs::create_dir_all(&sealed).expect("mkdir");
        std::fs::write(
            sealed.join("10-shell.json"),
            br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#,
        )
        .expect("write");
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o000))
            .expect("seal the directory");

        let found = find_env_key(&[SettingsSource::JsonDropIns(sealed.clone())], &wants_shell);

        // Restored before the assertion so the temporary directory can
        // always be cleaned up, whatever the assertion does.
        std::fs::set_permissions(&sealed, std::fs::Permissions::from_mode(0o755))
            .expect("unseal the directory");
        assert_eq!(
            found,
            Some(SettingsFinding {
                source: sealed,
                reason: "cannot be listed".to_string()
            }),
            "a directory that exists and cannot be listed is an obstacle, not an absence"
        );
    }

    /// The per-root project files, and the roots themselves: the agent's
    /// cwd and the workspace root are both covered, and so is the git root
    /// each sits in.
    #[test]
    fn project_settings_are_rooted_at_the_cwd_as_well_as_the_workspace() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        let nested = repo.join("crates/thing");
        std::fs::create_dir_all(&nested).expect("mkdir");
        std::fs::create_dir_all(repo.join(".git")).expect("git");
        let elsewhere = dir.path().join("elsewhere");
        std::fs::create_dir_all(&elsewhere).expect("mkdir");

        // cwd inside the repo, workspace root elsewhere: all three roots.
        let roots = project_roots(Some(&nested), Some(&elsewhere));
        for expected in [&nested, &repo, &elsewhere] {
            let expected = expected.canonicalize().expect("canonicalize");
            assert!(
                roots.contains(&expected),
                "{roots:?} is missing {expected:?}"
            );
        }

        let sources = project_sources(&roots);
        for root in &roots {
            for file in ["settings.json", "settings.local.json"] {
                assert!(
                    sources.contains(&SettingsSource::Json(root.join(".claude").join(file))),
                    "{sources:?} is missing {file} under {root:?}"
                );
            }
        }
        // Each path appears once however many roots coincide.
        let same = project_roots(Some(&elsewhere), Some(&elsewhere));
        assert_eq!(project_sources(&same).len(), 2);
    }

    /// The user document is named the way `Nm` names it, and lives where
    /// `CLAUDE_CONFIG_DIR` says.
    #[test]
    fn the_user_document_follows_the_cowork_switch() {
        let env = |pairs: Vec<(&'static str, &'static str)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            }
        };
        assert_eq!(
            user_source(&env(vec![("HOME", "/home/someone")])),
            Some(SettingsSource::Json(PathBuf::from(
                "/home/someone/.claude/settings.json"
            )))
        );
        assert_eq!(
            user_source(&env(vec![
                ("HOME", "/home/someone"),
                (COWORK_PLUGINS_ENV, "1")
            ])),
            Some(SettingsSource::Json(PathBuf::from(
                "/home/someone/.claude/cowork_settings.json"
            ))),
            "`Nm` switches the FILE NAME, not the directory"
        );
        assert_eq!(
            user_source(&env(vec![
                (CLAUDE_CONFIG_DIR_ENV, "/elsewhere"),
                ("HOME", "/home/someone")
            ])),
            Some(SettingsSource::Json(PathBuf::from(
                "/elsewhere/settings.json"
            )))
        );
        assert_eq!(user_source(&env(vec![])), None);
    }

    /// The managed enumeration covers the document, its drop-in directory
    /// and — where the platform has them — the MDM domain plists.
    #[test]
    fn the_managed_enumeration_covers_every_place_an_administrator_can_write() {
        let sources = managed_sources(
            &[PathBuf::from("/etc/claude-code")],
            Some(Path::new("/Library/Managed Preferences")),
        );
        assert!(sources.contains(&SettingsSource::Json(PathBuf::from(
            "/etc/claude-code/managed-settings.json"
        ))));
        assert!(sources.contains(&SettingsSource::JsonDropIns(PathBuf::from(
            "/etc/claude-code/managed-settings.d"
        ))));
        assert!(
            sources.contains(&SettingsSource::PreferenceDomain(PathBuf::from(
                "/Library/Managed Preferences/com.anthropic.claudecode.plist"
            )))
        );
        assert!(
            sources.contains(&SettingsSource::PreferenceDomainsUnder(PathBuf::from(
                "/Library/Managed Preferences"
            )))
        );
        // Without a preferences directory only the two file sources exist,
        // so a platform without MDM is not given phantom ones.
        assert_eq!(
            managed_sources(&[PathBuf::from("/etc/claude-code")], None).len(),
            2
        );
    }

    /// A preference-domain plist that cannot be converted is an obstacle,
    /// not an absence — the fail-closed rule, on the one source that needs
    /// an external tool to read it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_plist_that_cannot_be_converted_is_reported() {
        let dir = tempfile::tempdir().expect("tempdir");
        let preferences = dir.path().join("Managed Preferences");
        std::fs::create_dir_all(preferences.join("someone")).expect("mkdir");
        let sources = managed_sources(&[], Some(&preferences));

        assert_eq!(
            find_env_key(&sources, &wants_shell),
            None,
            "nothing is there yet"
        );

        // A plist `plutil` cannot make sense of.
        let broken = preferences.join(MANAGED_PREFERENCES_FILE);
        std::fs::write(&broken, b"this is not a plist").expect("write");
        let found = find_env_key(&sources, &wants_shell).expect("the broken plist is reported");
        assert_eq!(found.source, broken);
        assert!(found.reason.contains("plutil"), "{}", found.reason);
        std::fs::remove_file(&broken).expect("remove");

        // A real per-user plist that pins the shell.
        let per_user = preferences.join("someone").join(MANAGED_PREFERENCES_FILE);
        std::fs::write(
            &per_user,
            br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict><key>env</key><dict><key>CLAUDE_CODE_SHELL</key><string>/bin/zsh</string></dict></dict></plist>"#,
        )
        .expect("write");
        assert_eq!(
            find_env_key(&sources, &wants_shell),
            Some(SettingsFinding {
                source: per_user,
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            }),
            "a per-user MDM plist pins the shell exactly as the top-level one does"
        );
    }
}
