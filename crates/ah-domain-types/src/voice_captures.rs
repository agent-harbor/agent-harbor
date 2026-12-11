// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! The desktop's voice capture folder, as paths a sandbox must hide (#649).
//!
//! The desktop's audio entry (the Background Process's hold-to-talk worker
//! and always-on listener, `ah_background::audio::write_capture_file`)
//! records each clip to `<cache>/agent-harbor/voice-captures/<kind>-<pid>-<ms>.wav`,
//! `<cache>` being `dirs::cache_dir()` (`ah_background::audio::audio_capture_dir`).
//! A hold-to-talk clip whose transcription failed stays there so that it can
//! be retried, and with `save_audio` (on by default) a transcribed
//! hold-to-talk clip and a sent always-on utterance stay too (the always-on
//! listener deletes every clip it did not send). They are recordings of the
//! user's voice, and of whatever else the microphone heard, and a sandboxed agent
//! runs as the same user: unless the sandbox hides the folder, the agent can
//! read every kept clip. The folder lies in the user's cache directory:
//! outside every Agent Harbor state root ([`crate::agent_harbor_state`]) on
//! Linux and macOS, and on Windows inside one (`%LOCALAPPDATA%\agent-harbor`)
//! whose rules name other entries only, so no state-root rule covers it. It
//! is named here, and [`crate::agent_harbor_state::agent_harbor_sensitive_paths`]
//! adds it to the set every sandbox profile on every platform hides: the
//! Linux mount backend, the macOS Seatbelt deny rules, the Windows
//! AgentHarborFS blacklist and every resolved `SandboxSpec`. The Linux mount
//! backend covers it only when it exists as the sandbox starts (a mount can
//! only cover an existing path), like the other entries outside the state
//! roots: a folder the desktop creates during a session stays visible to
//! that session.
//!
//! `dirs::cache_dir()` (dirs 5, <https://docs.rs/dirs/5.0.1/dirs/fn.cache_dir.html>)
//! is:
//!
//! | Platform | Cache directory |
//! | -------- | --------------- |
//! | Linux and the other XDG systems | `$XDG_CACHE_HOME` when it is absolute, else `$HOME/.cache` |
//! | macOS | `$HOME/Library/Caches` |
//! | Windows | the `LocalAppData` known folder, which `dirs` asks the shell for (`SHGetKnownFolderPath`) rather than reading `%LOCALAPPDATA%`; that variable normally names it, and by default it is `%USERPROFILE%\AppData\Local` |
//!
//! The folder is named at the cache directory the launch's environment
//! selects and at the platform's default one. The desktop launcher is
//! started by the desktop session and a sandbox by `ah` in a shell, and the
//! two can disagree on the first while they agree on the second: a desktop
//! that records at the default is covered when the launching shell sets
//! `XDG_CACHE_HOME` (in a shell profile only, say) or, on Windows, lacks
//! `LOCALAPPDATA`. So Linux names both `$XDG_CACHE_HOME/…` and
//! `$HOME/.cache/…`, and Windows both `%LOCALAPPDATA%\…` and
//! `%USERPROFILE%\AppData\Local\…`. The reverse is not covered: a folder at
//! a cache directory only the desktop's environment names (`XDG_CACHE_HOME`
//! set for the desktop session, through the systemd user environment for
//! instance, but not for an `ah` started over SSH or from cron; on Windows a
//! `LocalAppData` known folder that neither the launch's `LOCALAPPDATA` nor
//! the profile default names) is not in the set. A location that does not
//! exist is harmless: the Linux mount backend skips it, and a rule-based
//! backend (Seatbelt, the AgentHarborFS classifier) denies it should it
//! appear. On macOS Seatbelt also pins its ancestors, as it does those of
//! every hidden path: the agent can no longer rename, unlink or re-mode
//! `~/Library/Caches` and `~/Library/Caches/agent-harbor` themselves, while
//! it can still create and write entries inside them.
//!
//! Only the folder is named. The cache directory and Agent Harbor's other
//! entries in it stay visible: a session's LLM request capture directory
//! (`request-capture/`, [`crate::capture_dir`]), whose CA copy the agent
//! reads, and on macOS the snapshot daemon's sockets (`run/`).
//!
//! Not named: the temporary directory that `audio_capture_dir` falls back to
//! for a process with no home at all (no usable `HOME` and no home in the
//! user database on Unix, no `LocalAppData` known folder on Windows). The
//! desktop launcher runs in a user's session, which has one; and the
//! temporary directory depends on the capturing process's own temporary
//! variables, which no launch can know.

use std::path::PathBuf;

use crate::agent_harbor_state::{APP_DIR_NAME, EnvLookup, StatePlatform, absolute_var};

/// The voice capture folder's name in Agent Harbor's directory of the user's
/// cache directory (`ah_background::audio::audio_capture_dir`).
pub const VOICE_CAPTURE_DIR_NAME: &str = "voice-captures";

/// The locations of the desktop's voice capture folder that `env` names on
/// `platform`, without touching the filesystem (see the module documentation
/// for why there can be more than one, and which ones it misses):
///
/// - Linux: `$XDG_CACHE_HOME/agent-harbor/voice-captures` when
///   `XDG_CACHE_HOME` is absolute, then `$HOME/.cache/agent-harbor/voice-captures`;
/// - macOS: `$HOME/Library/Caches/agent-harbor/voice-captures`;
/// - Windows: `%LOCALAPPDATA%\agent-harbor\voice-captures`, then
///   `%USERPROFILE%\AppData\Local\agent-harbor\voice-captures`.
///
/// Each once. On Linux and macOS the first is the folder `dirs::cache_dir()`
/// gives a process with this environment; on Windows `dirs` asks the shell
/// for the `LocalAppData` known folder instead of reading `LOCALAPPDATA`,
/// which normally names the same folder. Empty and relative values are
/// treated as unset, as `dirs` does for `XDG_CACHE_HOME` and as
/// [`crate::agent_harbor_state`] does for every variable: a relative value
/// names a different directory for every working directory.
pub fn voice_capture_dirs(platform: StatePlatform, env: EnvLookup<'_>) -> Vec<PathBuf> {
    let caches: Vec<PathBuf> = match platform {
        StatePlatform::Linux => [
            absolute_var(env, "XDG_CACHE_HOME"),
            absolute_var(env, "HOME").map(|home| home.join(".cache")),
        ]
        .into_iter()
        .flatten()
        .collect(),
        StatePlatform::MacOs => absolute_var(env, "HOME")
            .map(|home| home.join("Library").join("Caches"))
            .into_iter()
            .collect(),
        StatePlatform::Windows => [
            absolute_var(env, "LOCALAPPDATA"),
            absolute_var(env, "USERPROFILE").map(|profile| profile.join("AppData").join("Local")),
        ]
        .into_iter()
        .flatten()
        .collect(),
    };
    let mut out: Vec<PathBuf> = Vec::new();
    for dir in caches
        .into_iter()
        .map(|cache| cache.join(APP_DIR_NAME).join(VOICE_CAPTURE_DIR_NAME))
    {
        if !out.contains(&dir) {
            out.push(dir);
        }
    }
    out
}
