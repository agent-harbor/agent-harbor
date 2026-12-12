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
//! | remote managed settings (`A5`/`FR`/`Hu`/`FV`) | `<CLAUDE_CONFIG_DIR or $HOME/.claude>/remote-settings.json`, the cache of what the server delivered — the **highest** admin tier, above both of the next two |
//! | `policySettings` (`Pm`/`Rp`/`to`) | `<managed dir>/managed-settings.json`, then **every** `*.json` in `<managed dir>/managed-settings.d`, sorted, files or symlinks, dotfiles skipped (`k2t`) |
//! | macOS MDM | `/Library/Managed Preferences/com.anthropic.claudecode.plist` and the same file in each per-user directory |
//! | `userSettings` (`zAe`/`x2t`/`Nm`) | `<CLAUDE_CONFIG_DIR or $HOME/.claude>/settings.json`, or `cowork_settings.json` under `CLAUDE_CODE_USE_COWORK_PLUGINS` |
//! | `projectSettings` | `<cwd>/.claude/settings.json` — the agent's **cwd**, not a workspace root someone else computed |
//! | `localSettings` | `<git root, else cwd>/.claude/settings.local.json`, plus (`ame`) a second `<cwd>/.claude/settings.local.json` when the git root differs from the cwd |
//! | `flagSettings` | `--settings`, a file path or inline JSON |
//!
//! # `<CLAUDE_CONFIG_DIR or $HOME/.claude>` is shorthand, and the long form matters
//!
//! Two rows above name that directory. It is Claude Code's `be()`, and the
//! shorthand hides three cases that decide whether a document is read at
//! all — an **empty** `CLAUDE_CONFIG_DIR` (which relocates the documents to
//! the agent's **cwd**, not to the home directory), an **empty or unset**
//! `HOME` (which sends Claude Code to the **passwd database**, not to
//! nowhere), and a passwd lookup that fails (which leaves Claude Code with
//! no directory at all). [`config_dir`] is the one place those are
//! resolved, for the user document and the remote cache alike, and its
//! documentation carries the bundle and runtime measurements. A resolver
//! that answered "no directory" for an unset `HOME` would hand the caller
//! a silent absence for a file Claude Code reads — the exact shape of
//! failure this module exists to prevent.
//!
//! # The remote source, and the part of it that cannot be read
//!
//! Claude Code fetches "remote managed settings" from
//! `/api/claude_code/settings` and caches them in the file above. Read out
//! of the 2.1.272 bundle, an `env` block **survives** every filter on that
//! path and lands in the agent's environment:
//!
//! * the disk read (`Hu` → `Fu` → `ifn`) strips only `$`-prefixed keys
//!   other than `$schema`;
//! * a payload that is not verified this session is narrowed by `si`, which
//!   is `omitBy` over one denylist (`oi`) of proxy, endpoint, credential and
//!   config-home names — `SHELL`, `CLAUDE_CODE_SHELL` and
//!   `CLAUDE_CODE_SHELL_PREFIX` are in it nowhere. A **verified** payload
//!   (`FR` → `ri`) skips `si` entirely and is served raw;
//! * `C5` places the remote payload at tier 0, above the MDM plist and
//!   `managed-settings.json`, and `za` unions the tiers' `env` per key
//!   (`Ua`) with tier 0 winning, so a remote pin also beats an
//!   administrator's own file;
//! * `$Mr` merges `policySettings` last of all sources, and
//!   `applyConfigEnvironmentVariables` copies its `env` into `process.env`
//!   through `filterSettingsEnv`, whose drop sets (`k`, `x`, `J`, `z`, and
//!   the project-scope set `b`) hold none of the three. The early "safe"
//!   pass applies `userSettings`, `flagSettings` and `policySettings`
//!   wholesale (gated only by `vr`); the `XKe` benign-key filter is the
//!   *later* pass over `qo()`, and none of the three is in that benign set
//!   (`_l`) either, so neither pass is a filter on them.
//!
//! From there `bys` reads `CLAUDE_CODE_SHELL` then `SHELL` out of
//! `process.env`, and the Bash tool wraps with `CLAUDE_CODE_SHELL_PREFIX`:
//! the same two readers the rest of this defence is built around. So the
//! cache is a settings source like any other and is enumerated like one.
//!
//! Two things about it are **not** like the others, and are stated rather
//! than smoothed over:
//!
//! * [`REMOTE_SETTINGS_PATH_ENV`] is read here **in addition to** the
//!   default path, never instead of it. In 2.1.272 its reader is a stub
//!   (`function vw(){return}`), so Claude Code always reads the default and
//!   never looks at the variable: checking only the override would check a
//!   file Claude Code does not read and skip the one it does. The union is
//!   the fail-closed direction and is correct whichever way `vw` behaves in
//!   a later build. A second declared override,
//!   `CLAUDE_CODE_MOCK_REMOTE_SETTINGS`, is **dead**: its three occurrences
//!   in the bundle are the env registry entry
//!   (`CLAUDE_CODE_MOCK_REMOTE_SETTINGS:()=>wL`), the typed accessor
//!   `wL = I.str()`, and membership in the `si` denylist `oi` — nothing
//!   ever reads it.
//! * **What the server has delivered but has not yet cached cannot be seen
//!   from this machine at all.** The cache is written *after* a fetch
//!   succeeds, so a first-ever fetch in an armed session can install a pin
//!   that was nowhere on disk when the session was armed. There is no local
//!   artefact to read and no supported switch that turns the fetch off
//!   (2.1.272 has no `CLAUDE_CODE_DISABLE_REMOTE_SETTINGS`; the one override
//!   that exists is the stub above). Failing closed on it would mean
//!   refusing every session on every machine signed in to a first-party
//!   account, cache or no cache, which is not a defence anyone would keep
//!   switched on. It is recorded as a residual in
//!   `specs/Agent-Safety-Prompts.md` § "Coverage gaps" instead of being
//!   silently rounded down to "covered".
//!
//! # Fail closed, everywhere
//!
//! A source that *exists* but cannot be read, listed, parsed or converted is
//! reported as carrying what the caller is looking for. "I could not look"
//! is never "nothing is there": both callers use the answer to decide
//! whether to do something that is only safe when nothing is there.
//!
//! A source whose **path** cannot be worked out is the same answer, one
//! step earlier ([`SettingsSource::Unresolvable`]). A file that is absent
//! is still nothing and a directory that resolves but cannot be read is
//! still a pin; but a directory this process cannot name is not a safe
//! "nothing", because Claude Code's own resolution does not stop where
//! Agent Harbor's prediction of it ran out.
//!
//! # Keeping this honest against a future Claude Code
//!
//! `crates/ah-recorder/tests/claude_code_settings_sources.rs` reads the
//! **installed, version-pinned** `claude` binary and fails when a marker of
//! any source above is no longer in it. That catches a renamed or removed
//! source; an *added* one still needs a person to read the changelog, which
//! is why the table above cites the bundle's own function names.
//!
//! It also cannot see a path that is already in the binary and merely
//! *switches on*. The remote cache has exactly one of those. The save
//! function `oe(e, n, s)` takes a branch under
//! `if (N() && n !== undefined && !vw())` that writes the payload to the v5
//! **storage backend**, calls only `ape(FV(), s)` — the
//! `remote-settings.json.signature.json` sidecar, **not** the settings file
//! — and returns; `Fu()` correspondingly prefers `qn()?.content` over the
//! file. On that branch the file this module reads is never written and
//! goes stale (or never appears) while Claude Code serves the payload from
//! the backend. It is inert in 2.1.272 because the only thing that can
//! supply that backend is a stub: the chunk re-exports `Bdn` under its own
//! name, `tryCreateV5Backend`, and its whole body is
//! `function Bdn(){if(!N())return;return}` — `undefined` on both paths.
//! `pinStorageV5FromEnv` (`Iqn`, called with no argument from the CLI
//! entry) takes it as its default provider and yields `backend: undefined`,
//! so `n` is `undefined` whatever the run-time pin `N()` says, and `cgt`
//! returns early with "storage prime skipped". Every literal involved is
//! already in the binary, so the drift guard would stay green through that
//! switch: it needs a person reading the changelog, which is why it is
//! written down here, and `tryCreateV5Backend` growing a body is the thing
//! to re-check.

use ah_process_output::ReliableOutput;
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

/// The directory `be()` joins onto `os.homedir()` when
/// [`CLAUDE_CONFIG_DIR_ENV`] is not set.
pub const USER_CONFIG_DIR_NAME: &str = ".claude";

/// The cache of the settings the server delivered (`sfn`), under the same
/// directory as [`USER_SETTINGS_FILE`].
pub const REMOTE_SETTINGS_CACHE_FILE: &str = "remote-settings.json";

/// Relocates [`REMOTE_SETTINGS_CACHE_FILE`] — in a Claude Code that reads
/// it. 2.1.272 does not: `FV` is `vw() ?? join(be(), sfn)` and `vw` is
/// `function vw(){return}`. Read here anyway, because honouring an override
/// that turns out to be live is the safe direction and ignoring one that
/// does is not.
pub const REMOTE_SETTINGS_PATH_ENV: &str = "CLAUDE_CODE_REMOTE_SETTINGS_PATH";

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
    /// A document Claude Code will read whose **path this process cannot
    /// name** ([`config_dir`] could not resolve the directory it lives in).
    ///
    /// Always reported as carrying what the caller is looking for. It is the
    /// strongest form of the rule the rest of this module already follows:
    /// "I could not look" is never "nothing is there", and not being able to
    /// say *where* Claude Code will read its settings from is not being able
    /// to look at all.
    Unresolvable {
        /// What to call it in a message, since it has no path.
        label: String,
        /// Why the path could not be resolved.
        reason: String,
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
        SettingsSource::Unresolvable { label, reason } => Some(SettingsFinding {
            source: PathBuf::from(label),
            reason: reason.clone(),
        }),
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
    let mut command = std::process::Command::new("plutil");
    command
        .args(["-convert", "json", "-o", "-"])
        .arg(plist)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    // Only its streams: no descriptor of the recorder's (#666).
    #[cfg(unix)]
    let converted = crate::child_fds::only_standard_streams(&mut command)
        .and_then(|command| command.reliable_output());
    #[cfg(not(unix))]
    let converted = command.reliable_output();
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

/// The directory Claude Code reads its user-level documents from — `be()`
/// in the 2.1.272 bundle — resolved the way `be()` resolves it, or the
/// reason this process cannot name it.
///
/// `cwd` is the **agent's** working directory, not the recorder's idea of a
/// workspace: two of `be()`'s outcomes are relative paths, and a relative
/// path is opened against the working directory of the process that opens
/// it. (In `ah agent record` they are the same directory — `pty_config.cwd`
/// is never set, so the agent inherits the recorder's — but passing it is
/// what makes that an assumption this module states rather than one it
/// silently relies on.)
///
/// # What `be()` is, read out of the bundle
///
/// At byte offset `167_125_246` of
/// `claude-code-2.1.272`'s `.claude-wrapped`:
///
/// ```text
/// import{homedir as R}from"os";
/// import{basename as g,dirname as O,join as a,resolve as t}from"path";
/// function s(){return process.env.CLAUDE_CONFIG_DIR}
/// var be=ms(()=>(s()??a(R(),".claude")).normalize("NFC"),s);
/// ```
///
/// Three things in that line decide this function, and each is a case the
/// previous version of it got wrong:
///
/// * **`s()` is the raw `process.env` read**, not one of the bundle's typed
///   accessors, and `??` is *nullish* coalescing. An **empty**
///   `CLAUDE_CONFIG_DIR` is therefore a value, not an absence: `be()` is
///   `""`, and `join("", "settings.json")` is the bare name
///   `settings.json`, which Claude Code opens **against its own working
///   directory**. The same is true of any relative value. Measured with
///   `node -e` over the same expression (node 24.14.1, which shares
///   `path.join`'s semantics): `CLAUDE_CONFIG_DIR=` yields
///   `{"dir":"","settings":"settings.json"}`.
/// * **`homedir()` is consulted only when `CLAUDE_CONFIG_DIR` is absent**,
///   and it does not stop at `HOME`. Claude Code 2.1.272 is a Bun 1.4.3
///   single-file executable (`Bun/1.4.3` at offset `58_609_992`; the
///   bundle's module ids are `/$bunfs/root/chunk-*.js`), and Bun's
///   `os.homedir()` on POSIX — `homedir()` in `src/runtime/node/node_os.rs`
///   at tag `bun-v1.4.3` — is: `HOME` **when it is set and non-empty**,
///   otherwise `getpwuid_r(geteuid()).pw_dir`, otherwise a thrown
///   `ENOENT`. So an **empty** `HOME` behaves exactly like an unset one,
///   and an unset one still finds a settings document through the passwd
///   database. A resolver that answered "nothing" here would miss the file
///   Claude Code actually reads.
/// * **Nothing is left** when the passwd lookup also fails. `be()` throws,
///   and this function reports that rather than inventing a path — see
///   [`SettingsSource::Unresolvable`].
///
/// Bun's rule is a deliberate *divergence* from Node, which is why it had
/// to be read rather than assumed: Node's `os.homedir()` is libuv's
/// `uv_os_homedir`, whose `uv_os_getenv("HOME")` succeeds on an empty
/// string, so Node returns `""` and resolves `.claude` against the cwd.
/// Measured here on node 24.14.1: `HOME= node -e 'os.homedir()'` is `""`
/// while `env -u HOME` gives `/Users/<user>`, the passwd entry
/// (`os.userInfo().homedir`, which ignores `HOME`, agrees). If a later
/// Claude Code is built on a runtime with libuv's rule instead, the
/// empty-`HOME` case moves from the passwd home to the agent's cwd — the
/// drift guard's `the_configuration_directory_is_still_resolved_the_way_
/// this_module_resolves_it` records the shape of `be()` itself, and the
/// runtime's rule is named here for the next re-derivation.
///
/// # Not reproduced: `.normalize("NFC")`
///
/// `be()` NFC-normalises the directory. This function does not, because
/// APFS and HFS+ are normalisation-insensitive, so a decomposed and a
/// composed spelling of the same path open the same file. It is recorded
/// here rather than left as an unexplained difference.
pub fn config_dir(
    env: &dyn Fn(&str) -> Option<OsString>,
    cwd: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(configured) = env(CLAUDE_CONFIG_DIR_ENV) {
        let described = format!("{CLAUDE_CONFIG_DIR_ENV}={:?}", configured.to_string_lossy());
        return anchor(PathBuf::from(configured), cwd, &described);
    }
    if let Some(home) = env("HOME").filter(|home| !home.is_empty()) {
        let described = format!("HOME={:?}", home.to_string_lossy());
        return anchor(
            PathBuf::from(home).join(USER_CONFIG_DIR_NAME),
            cwd,
            &described,
        );
    }
    // `ah_core::user_home::resolve_real_user_home` is this workspace's
    // `getpwuid` resolver, already used wherever Agent Harbor has to look
    // past a redirected `HOME`; a third copy of the lookup is how the two
    // would drift. It reads `_AH_TEST_HOME` first, which is what lets a
    // test exercise this branch without depending on the host's own passwd
    // entry, and production never sets that name.
    //
    // One documented difference from Bun: it asks `getpwuid_r(getuid())`
    // where Bun asks for the **effective** uid. Reaching a case where they
    // differ needs `ah agent record` to run set-uid *and* the agent's
    // `HOME` to be unset; it is named here rather than papered over.
    ah_core::user_home::resolve_real_user_home()
        .map(|home| home.join(USER_CONFIG_DIR_NAME))
        .ok_or_else(|| {
            format!(
                "neither {CLAUDE_CONFIG_DIR_ENV} nor a non-empty HOME is set for the agent and \
                 this host's passwd database has no home directory for the current user, so \
                 there is no way to say which directory Claude Code would read its settings \
                 from"
            )
        })
}

/// A directory `be()` produced, made absolute the way Claude Code's own
/// `open` would: an absolute one as written, a relative one (including the
/// empty string) against the agent's working directory.
fn anchor(dir: PathBuf, cwd: Option<&Path>, described: &str) -> Result<PathBuf, String> {
    if dir.is_absolute() {
        return Ok(dir);
    }
    let Some(cwd) = cwd else {
        return Err(format!(
            "{described}, so Claude Code would read its settings from a path relative to the \
             agent's working directory, and this process was not given one"
        ));
    };
    if dir.as_os_str().is_empty() {
        return Ok(cwd.to_path_buf());
    }
    Ok(cwd.join(dir))
}

/// The user settings document, under [`config_dir`], named
/// [`USER_SETTINGS_FILE`] or [`COWORK_USER_SETTINGS_FILE`] exactly as
/// Claude Code's `Nm` names it.
///
/// There is always one: a directory that cannot be resolved yields a
/// [`SettingsSource::Unresolvable`], not an absence. Claude Code does not
/// stop looking because this process ran out of ways to predict where it
/// looks.
#[must_use]
pub fn user_source(env: &dyn Fn(&str) -> Option<OsString>, cwd: Option<&Path>) -> SettingsSource {
    let cowork = env(COWORK_PLUGINS_ENV).is_some_and(|value| !value.is_empty());
    let file = if cowork {
        COWORK_USER_SETTINGS_FILE
    } else {
        USER_SETTINGS_FILE
    };
    match config_dir(env, cwd) {
        Ok(dir) => SettingsSource::Json(dir.join(file)),
        Err(reason) => SettingsSource::Unresolvable {
            label: format!("the Claude Code user settings document ({file})"),
            reason,
        },
    }
}

/// Every place the cache of the server-delivered settings could be: the
/// [`REMOTE_SETTINGS_PATH_ENV`] override when it is set, **and always** the
/// default under the same directory as [`user_source`]'s document.
///
/// This is an administrator source: it is merged into `policySettings`, at
/// a **higher** tier than the MDM plist and `managed-settings.json`, so it
/// is enumerated alongside [`managed_sources`] rather than with the user's
/// own document that happens to share its directory.
///
/// # Why both, and never only the override
///
/// `FV()` is `vw() ?? join(be(), "remote-settings.json")`, and in 2.1.272
/// `vw` is `function vw(){return}` — so Claude Code **always** reads the
/// default path and **never** looks at the variable. Returning only the
/// override would therefore check a file Claude Code does not read while
/// skipping the one it does: with that variable exported anywhere in the
/// agent's environment, a `CLAUDE_CODE_SHELL` pin sitting in the real cache
/// would pass unseen and the session would arm veto-dead. The variable is
/// reachable from a plain `export` or an `ah agent record -e`, and naming
/// it in the spec invites an operator to point it at a nonexistent path in
/// the belief that this turns remote settings off — which would be exactly
/// the blinding case.
///
/// Returning the union is a strict superset that is correct whichever way
/// `vw` behaves: today the override path is a file nothing reads (so it is
/// almost always absent and costs one `exists()`), and in a build that
/// revives `vw` it is the file that matters while the default becomes the
/// spare. Over-reading one path is the fail-closed direction; under-reading
/// the live one is not.
#[must_use]
pub fn remote_managed_sources(
    env: &dyn Fn(&str) -> Option<OsString>,
    cwd: Option<&Path>,
) -> Vec<SettingsSource> {
    let mut sources = Vec::new();
    if let Some(override_path) = env(REMOTE_SETTINGS_PATH_ENV) {
        if !override_path.is_empty() {
            let described = format!(
                "{REMOTE_SETTINGS_PATH_ENV}={:?}",
                override_path.to_string_lossy()
            );
            sources.push(
                match anchor(PathBuf::from(override_path), cwd, &described) {
                    Ok(path) => SettingsSource::Json(path),
                    Err(reason) => SettingsSource::Unresolvable {
                        label: format!(
                            "the Claude Code remote-settings cache named by \
                             {REMOTE_SETTINGS_PATH_ENV}"
                        ),
                        reason,
                    },
                },
            );
        }
    }
    match config_dir(env, cwd) {
        // An override that already names the default path must not make it
        // a second source; `find_env_key` would report the same document
        // twice over.
        Ok(dir) => {
            let default = SettingsSource::Json(dir.join(REMOTE_SETTINGS_CACHE_FILE));
            if !sources.contains(&default) {
                sources.push(default);
            }
        }
        Err(reason) => sources.push(SettingsSource::Unresolvable {
            label: format!("the Claude Code remote-settings cache ({REMOTE_SETTINGS_CACHE_FILE})"),
            reason,
        }),
    }
    sources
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

    /// Sets a process-global environment variable for the life of the
    /// value and puts back whatever was there before — including when the
    /// test panics, so a failing assertion cannot leak the override into
    /// the next test.
    struct EnvVarGuard {
        key: &'static str,
        original: Option<OsString>,
    }

    impl EnvVarGuard {
        fn set(key: &'static str, value: &Path) -> Self {
            let original = std::env::var_os(key);
            std::env::set_var(key, value);
            Self { key, original }
        }
    }

    impl Drop for EnvVarGuard {
        fn drop(&mut self) {
            match self.original.take() {
                Some(value) => std::env::set_var(self.key, value),
                None => std::env::remove_var(self.key),
            }
        }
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
        let cwd = Path::new("/agent/cwd");
        assert_eq!(
            user_source(&env(vec![("HOME", "/home/someone")]), Some(cwd)),
            SettingsSource::Json(PathBuf::from("/home/someone/.claude/settings.json"))
        );
        assert_eq!(
            user_source(
                &env(vec![("HOME", "/home/someone"), (COWORK_PLUGINS_ENV, "1")]),
                Some(cwd)
            ),
            SettingsSource::Json(PathBuf::from("/home/someone/.claude/cowork_settings.json")),
            "`Nm` switches the FILE NAME, not the directory"
        );
        assert_eq!(
            user_source(
                &env(vec![
                    (CLAUDE_CONFIG_DIR_ENV, "/elsewhere"),
                    ("HOME", "/home/someone")
                ]),
                Some(cwd)
            ),
            SettingsSource::Json(PathBuf::from("/elsewhere/settings.json"))
        );
    }

    /// `be()`'s three unobvious cases, for **both** documents that live in
    /// the directory it resolves: an empty `CLAUDE_CONFIG_DIR` (a value, not
    /// an absence — the documents move to the agent's cwd), an empty or
    /// unset `HOME` (the passwd database, not nothing), and a directory that
    /// cannot be named at all (an obstacle, not an absence).
    ///
    /// Hermetic: no case reads the developer's real `~/.claude`. The passwd
    /// branch is pointed at a temporary directory through
    /// `_AH_TEST_HOME` — the override
    /// `ah_core::user_home::resolve_real_user_home` already honours — so it
    /// does not depend on this host's own passwd entry naming anything in
    /// particular. The override is process-global, hence `serial`.
    #[test]
    #[serial_test::serial]
    fn the_configuration_directory_is_resolved_the_way_claude_code_resolves_it() {
        let env = |pairs: Vec<(&'static str, &'static str)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            }
        };
        let cwd = Path::new("/agent/cwd");
        let dir = tempfile::tempdir().expect("tempdir");
        let passwd_home = dir.path().join("passwd-home");
        let _passwd = EnvVarGuard::set(ah_core::user_home::AH_TEST_HOME_ENV, &passwd_home);
        let resolved = |pairs: Vec<(&'static str, &'static str)>, cwd: Option<&Path>| {
            (
                user_source(&env(pairs.clone()), cwd),
                remote_managed_sources(&env(pairs), cwd),
            )
        };

        // 1. `s() ?? …` is NULLISH coalescing over the raw `process.env`
        //    read, so an empty export is a value: `be()` is `""` and every
        //    `join(be(), …)` is a bare file name, opened against the
        //    agent's working directory. Measured with the same expression
        //    under node: `CLAUDE_CONFIG_DIR= ` gives `{"dir":""}`.
        let (user, remote) = resolved(vec![(CLAUDE_CONFIG_DIR_ENV, ""), ("HOME", "/h")], Some(cwd));
        assert_eq!(
            user,
            SettingsSource::Json(PathBuf::from("/agent/cwd/settings.json")),
            "an empty CLAUDE_CONFIG_DIR is a value `be()` keeps, not an absence it falls \
             through: the user document moves to the agent's cwd, NOT to $HOME/.claude"
        );
        assert_eq!(
            remote,
            vec![SettingsSource::Json(PathBuf::from(
                "/agent/cwd/remote-settings.json"
            ))],
            "and the remote cache moves with it"
        );
        // A relative value is the same rule, one step less degenerate.
        let (user, _) = resolved(vec![(CLAUDE_CONFIG_DIR_ENV, "cfg")], Some(cwd));
        assert_eq!(
            user,
            SettingsSource::Json(PathBuf::from("/agent/cwd/cfg/settings.json"))
        );

        // 2. Bun 1.4.3's `os.homedir()` takes `HOME` only when it is set
        //    and non-empty, and otherwise reads the passwd entry. Both
        //    shapes must land on the passwd home, and neither may answer
        //    "nothing is there".
        let passwd_claude = passwd_home.join(".claude");
        for (what, pairs) in [
            ("an unset HOME", vec![]),
            ("an empty HOME", vec![("HOME", "")]),
        ] {
            let (user, remote) = resolved(pairs, Some(cwd));
            assert_eq!(
                user,
                SettingsSource::Json(passwd_claude.join(USER_SETTINGS_FILE)),
                "{what} sends Claude Code to the passwd database, so the user document is \
                 still read and must still be enumerated"
            );
            assert_eq!(
                remote,
                vec![SettingsSource::Json(
                    passwd_claude.join(REMOTE_SETTINGS_CACHE_FILE)
                )],
                "{what}: the remote cache lives in the same directory"
            );
        }
        // The control that keeps the two above from being "always the
        // passwd home": a real HOME still wins over it.
        let (user, _) = resolved(vec![("HOME", "/home/someone")], Some(cwd));
        assert_eq!(
            user,
            SettingsSource::Json(PathBuf::from("/home/someone/.claude/settings.json"))
        );

        // 3. A directory that cannot be named is an obstacle. With no cwd
        //    to anchor it to, an empty CLAUDE_CONFIG_DIR leaves nowhere to
        //    look — and "I could not look" is never "nothing is there".
        let (user, remote) = resolved(vec![(CLAUDE_CONFIG_DIR_ENV, "")], None);
        let found = find_env_key(&[user], &wants_shell)
            .expect("a user document whose directory cannot be named is reported");
        assert!(
            found.reason.contains("working directory"),
            "{}",
            found.reason
        );
        let found = find_env_key(&remote, &wants_shell)
            .expect("so is the remote cache in the same directory");
        assert!(
            found.reason.contains("working directory"),
            "{}",
            found.reason
        );
        // And the same environment WITH a cwd is not an obstacle, so the
        // report above is about the missing anchor and not about the
        // variable being set.
        let (user, remote) = resolved(vec![(CLAUDE_CONFIG_DIR_ENV, "")], Some(dir.path()));
        assert_eq!(find_env_key(&[user], &wants_shell), None);
        assert_eq!(find_env_key(&remote, &wants_shell), None);

        // End to end on the branch that was missing entirely: a pin in the
        // passwd-resolved directory is found, with no HOME anywhere.
        std::fs::create_dir_all(&passwd_claude).expect("mkdir");
        let document = passwd_claude.join(USER_SETTINGS_FILE);
        let (user, _) = resolved(vec![], Some(cwd));
        assert_eq!(
            find_env_key(std::slice::from_ref(&user), &wants_shell),
            None,
            "nothing is there yet"
        );
        std::fs::write(&document, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#).expect("write");
        assert_eq!(
            find_env_key(&[user], &wants_shell),
            Some(SettingsFinding {
                source: document,
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            }),
            "a shell pin in the directory Claude Code reaches through the passwd database \
             reaches the agent exactly as one under $HOME/.claude does"
        );
    }

    /// The remote cache is read from the directory `be()` resolves, the
    /// [`REMOTE_SETTINGS_PATH_ENV`] override is read **as well as** that
    /// default and never instead of it, and both get the same fail-closed
    /// treatment as every other document: absent is nothing, unparseable
    /// is a pin, and an `env` pin is found and named.
    #[test]
    fn the_remote_cache_is_a_source_with_the_same_rules_as_the_rest() {
        let env = |pairs: Vec<(&'static str, &'static str)>| {
            move |name: &str| {
                pairs
                    .iter()
                    .find(|(key, _)| *key == name)
                    .map(|(_, value)| OsString::from(*value))
            }
        };
        let json = |path: &str| SettingsSource::Json(PathBuf::from(path));
        let cwd = Path::new("/agent/cwd");

        // Where it lives: `$HOME/.claude`, moved by `CLAUDE_CONFIG_DIR`.
        assert_eq!(
            remote_managed_sources(&env(vec![("HOME", "/home/someone")]), Some(cwd)),
            vec![json("/home/someone/.claude/remote-settings.json")]
        );
        assert_eq!(
            remote_managed_sources(
                &env(vec![
                    (CLAUDE_CONFIG_DIR_ENV, "/elsewhere"),
                    ("HOME", "/home/someone")
                ]),
                Some(cwd)
            ),
            vec![json("/elsewhere/remote-settings.json")],
            "the cache follows the config directory, exactly as the user document does"
        );

        // The override is read IN ADDITION TO the default, never instead
        // of it. `vw` is a stub in 2.1.272, so the default is the path
        // Claude Code really reads; dropping it here would check a file
        // Claude Code never opens and skip the one it does, and an
        // exported `CLAUDE_CODE_REMOTE_SETTINGS_PATH` would blind the
        // whole check.
        assert_eq!(
            remote_managed_sources(
                &env(vec![
                    (REMOTE_SETTINGS_PATH_ENV, "/tmp/pinned.json"),
                    (CLAUDE_CONFIG_DIR_ENV, "/elsewhere"),
                    ("HOME", "/home/someone")
                ]),
                Some(cwd)
            ),
            vec![
                json("/tmp/pinned.json"),
                json("/elsewhere/remote-settings.json")
            ],
            "the override is read as well as the default, override first"
        );
        // An override naming the default is not two sources.
        assert_eq!(
            remote_managed_sources(
                &env(vec![
                    (
                        REMOTE_SETTINGS_PATH_ENV,
                        "/home/someone/.claude/remote-settings.json"
                    ),
                    ("HOME", "/home/someone")
                ]),
                Some(cwd)
            ),
            vec![json("/home/someone/.claude/remote-settings.json")],
            "the same document must not be reported twice"
        );
        // A blank override is not a path; the default still applies.
        assert_eq!(
            remote_managed_sources(
                &env(vec![
                    (REMOTE_SETTINGS_PATH_ENV, ""),
                    ("HOME", "/home/someone")
                ]),
                Some(cwd)
            ),
            vec![json("/home/someone/.claude/remote-settings.json")]
        );

        // How it is read. A real directory, so `exists()` answers honestly.
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path().join("home");
        let config = home.join(".claude");
        std::fs::create_dir_all(&config).expect("mkdir");
        let home = home.to_string_lossy().into_owned();
        let sources = remote_managed_sources(
            &|name: &str| (name == "HOME").then(|| OsString::from(&home)),
            Some(cwd),
        );
        let cache = config.join(REMOTE_SETTINGS_CACHE_FILE);

        // Nothing fetched yet: nothing is there.
        assert_eq!(find_env_key(&sources, &wants_shell), None);

        // A cache the server filled with an unrelated pin is still nothing.
        std::fs::write(&cache, br#"{"env":{"ANTHROPIC_MODEL":"x"}}"#).expect("write");
        assert_eq!(find_env_key(&sources, &wants_shell), None);

        // One that pins the shell is found, and named by its path.
        std::fs::write(&cache, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#).expect("write");
        assert_eq!(
            find_env_key(&sources, &wants_shell),
            Some(SettingsFinding {
                source: cache.clone(),
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            }),
            "a remote-delivered pin reaches the agent's shell like any other, so it must be found"
        );

        // A cache that is there and cannot be parsed hides whatever the
        // server put in it: "I could not look" is not "nothing is there".
        std::fs::write(&cache, b"{not json").expect("write");
        let found = find_env_key(&sources, &wants_shell).expect("an unparseable cache is reported");
        assert_eq!(found.source, cache);
        assert!(found.reason.contains("cannot be read"), "{}", found.reason);

        // Removing the single file this test created restores the absence.
        std::fs::remove_file(&cache).expect("remove the nonce cache this test wrote");
        assert_eq!(find_env_key(&sources, &wants_shell), None);

        // The blocker this shape exists to prevent, end to end: an
        // override naming a path that does not exist must NOT hide a pin
        // in the cache Claude Code actually reads.
        std::fs::write(&cache, br#"{"env":{"CLAUDE_CODE_SHELL":"/bin/zsh"}}"#).expect("write");
        let missing_override = dir.path().join("no-such-remote-settings.json");
        let blinded = remote_managed_sources(
            &|name: &str| match name {
                "HOME" => Some(OsString::from(&home)),
                REMOTE_SETTINGS_PATH_ENV => Some(OsString::from(missing_override.as_os_str())),
                _ => None,
            },
            Some(cwd),
        );
        assert_eq!(
            find_env_key(&blinded, &wants_shell),
            Some(SettingsFinding {
                source: cache.clone(),
                reason: "set CLAUDE_CODE_SHELL in env".to_string()
            }),
            "an exported CLAUDE_CODE_REMOTE_SETTINGS_PATH must not blind the check: `vw` is a \
             stub in 2.1.272, so the default path is the one Claude Code reads"
        );
        std::fs::remove_file(&cache).expect("remove the nonce cache this test wrote");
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
