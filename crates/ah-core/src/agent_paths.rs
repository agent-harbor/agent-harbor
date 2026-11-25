// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Platform-aware on-disk locations for third-party agent state.
//!
//! Several third-party agents do NOT use the XDG layout on Windows, so a
//! home-relative path that is correct on Linux/macOS silently points at a
//! directory the agent never touches on Windows. Every Agent Harbor component
//! that needs such a location (launcher, recorder session watcher, session
//! forker, session writer, supervised-run cleanup) must derive it from the
//! helpers here rather than re-deriving it, so the producer and the consumers
//! can never drift apart.
//!
//! # Goose
//!
//! Goose resolves its config/data directories through the [`etcetera`] crate:
//!
//! ```text
//! // goose 1.28: crates/goose/src/config/paths.rs
//! if let Ok(root) = std::env::var("GOOSE_PATH_ROOT") {
//!     PathBuf::from(root).join("data")
//! } else {
//!     choose_app_strategy(/* Block, Block, goose */)?.data_dir()
//! }
//! // + "sessions/sessions.db"
//! ```
//!
//! `etcetera::choose_app_strategy` selects the `Xdg` strategy on unix and the
//! `Windows` strategy on Windows, and the two disagree about everything:
//!
//! | | data dir | sessions store |
//! |---|---|---|
//! | unix (`Xdg`) | `$XDG_DATA_HOME/goose` (default `~/.local/share/goose`) | `<data>/sessions/sessions.db` |
//! | Windows (`Windows`) | `%APPDATA%\Block\goose\data` | `<data>\sessions\sessions.db` |
//!
//! The `Windows` strategy anchors on the *roaming* `%APPDATA%` (i.e.
//! `<home>\AppData\Roaming`), appends `<author>\<app_name>`, and then a
//! `config` / `data` / `cache` leaf per directory kind — it IGNORES the `XDG_*`
//! variables entirely. That is why redirecting only `XDG_DATA_HOME` at a
//! sandboxed home is a no-op for goose on Windows, and why watching
//! `<home>/.local/share/goose/sessions` there observes nothing.
//!
//! References:
//! - goose path precedence: <https://github.com/block/goose/blob/main/crates/goose/src/config/paths.rs>
//! - goose session store: <https://github.com/block/goose/blob/main/crates/goose/src/session/session_manager.rs>
//! - `etcetera` Windows strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Windows.html>
//! - `etcetera` XDG strategy: <https://docs.rs/etcetera/latest/etcetera/app_strategy/struct.Xdg.html>
//!
//! [`etcetera`]: https://docs.rs/etcetera
//!
//! # OpenCode
//!
//! Unlike goose, OpenCode uses the XDG layout on EVERY platform, Windows and
//! macOS included. Its global paths come from the XDG base directories
//! (`xdg-basedir` until August 2026, then an inlined copy of the same rule):
//!
//! ```text
//! // opencode packages/util/src/global-roots.ts (dev, 2026-08)
//! const home = os.homedir()
//! const data = process.env.XDG_DATA_HOME || (home ? path.join(home, ".local", "share") : undefined)
//! // roots(app).data = path.join(data, "opencode")
//! ```
//!
//! The released binaries 1.14.51 to 1.18.31 carry the same expression in
//! their embedded bundle. So OpenCode's data directory (the one that holds
//! `opencode.db`, `storage/`, `snapshot/`, `log/` and `auth.json`) is
//! `$XDG_DATA_HOME/opencode` when that variable is set and non-empty, and
//! `~/.local/share/opencode` otherwise:
//!
//! | | data dir |
//! |---|---|
//! | Linux, macOS, Windows | `$XDG_DATA_HOME/opencode` (default `~/.local/share/opencode`) |
//!
//! OpenCode has no `%LOCALAPPDATA%` or `~/Library/Application Support`
//! default. On Windows, though, `XDG_DATA_HOME` is usually set to
//! `%LOCALAPPDATA%` when it is set at all (Windows' counterpart of
//! `~/.local/share`), and a store written under it stays there when the
//! variable later changes or is absent from the reader's environment
//! (eli-pc: `opencode.db` with 1,129 sessions under `%LOCALAPPDATA%\opencode`,
//! and an older store under `~\.local\share\opencode`). A reader of whole
//! stores therefore reads every directory of
//! [`opencode_data_dir_candidates`], and a writer targets the one directory
//! OpenCode would use now, [`opencode_data_dir`].
//!
//! Two OpenCode inputs are deliberately not modeled:
//!
//! - a relative `XDG_DATA_HOME`: OpenCode joins it to its own working
//!   directory, which a reader cannot know. The XDG Base Directory
//!   Specification says such a value "should be considered invalid and
//!   ignored"; it is ignored here, so the default directory applies;
//! - `OPENCODE_DB`: names the database file itself (relative to the data
//!   directory unless absolute), a per-run override used by tests. A store
//!   under an arbitrary name is not recognizable by its path.
//!
//! References:
//! - OpenCode global roots: <https://github.com/anomalyco/opencode/blob/dev/packages/util/src/global-roots.ts>
//!   (formerly `packages/opencode/src/global/index.ts` of `sst/opencode`)
//! - `xdg-basedir`: <https://github.com/sindresorhus/xdg-basedir/blob/main/index.js>
//! - XDG Base Directory Specification: <https://specifications.freedesktop.org/basedir-spec/latest/>
//!
//! # Gemini
//!
//! Gemini CLI identifies a project by TWO different spellings of the same
//! directory, and they must never be swapped. See [`gemini_project_key`].
//!
//! # Codex
//!
//! Codex finds a thread by UUID among the rollouts under `$CODEX_HOME/sessions`.
//! See [`codex_rollout_relative_path`].

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};

/// The rollout path, relative to `$CODEX_HOME`, under which `codex` finds the
/// thread `thread_id` created at `created_at`:
/// `sessions/YYYY/MM/DD/rollout-YYYY-MM-DDThh-mm-ss-<thread_id>.jsonl`.
///
/// `codex` looks a thread up by ID in its state database and falls back to a
/// search of `sessions/` for a rollout named after the ID, so `thread_id` must
/// be the `id` in the file's `session_meta` header
/// (`ah_agents::CodexSessionWriter` writes both).
pub fn codex_rollout_relative_path(thread_id: &str, created_at: DateTime<Utc>) -> PathBuf {
    PathBuf::from("sessions")
        .join(created_at.format("%Y").to_string())
        .join(created_at.format("%m").to_string())
        .join(created_at.format("%d").to_string())
        .join(format!(
            "rollout-{}-{thread_id}.jsonl",
            created_at.format("%Y-%m-%dT%H-%M-%S")
        ))
}

/// AH control-plane state belongs to the ACP client/recorder, not to the
/// untrusted vendor subprocess it launches. Both the HOME-projection filter in
/// the ACP client (`ah-tui`) and the final subprocess builder in
/// `ah_agents::agent_init::spawn_and_initialize` apply this one policy:
/// filtering explicit overrides alone cannot remove a value the child would
/// otherwise INHERIT from the client's own process environment, so the spawn
/// path must strip these keys again on the `Command`. Remote command routing
/// (`AH_CMDTRACE_*`, `AH_REMOTE_COMMAND_EXEC_SOCKET`) has a separate,
/// agent-class-specific policy and is deliberately not listed here.
pub const ACP_AGENT_FORBIDDEN_ENV_KEYS: &[&str] = &[
    // The raw values the proxy masks from the agent.
    "AH_SHIELD_SECRET",
    "AH_SHIELD_FROM",
    "AH_SHIELD_ENV",
    "AH_HOME",
    "AH_DAEMON_PID_FILE",
    "AH_DAEMON_CONTROL_SOCK",
    "AH_DAEMON_DB_PATH",
    "AH_SOCKET_DIR",
    "AH_TASK_MANAGER_DIRECT_SOCKET",
    crate::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_PID_FILE_ENV,
    crate::task_manager_wire::TASK_MANAGER_DIRECT_SOCKET_DAEMON_OBSERVED_ENV,
    // The daemon the wrapper's daemon-client route reports to, handed over
    // past the `AH_HOME` scrub (`crate::task_manager_wire::AcpClientDaemon`).
    crate::task_manager_wire::ACP_CLIENT_DAEMON_PID_FILE_ENV,
    crate::task_manager_wire::ACP_CLIENT_DAEMON_CONTROL_SOCK_ENV,
    "AH_TASK_MANAGER_PIPE",
    "AH_TASK_MANAGER_SOCKET",
    // The command supervisor a launch runs under (macOS), named for that one
    // hop (`ah_proc_contain::walk::tree_signal_sender`): a vendor agent, its
    // tools or a launch it makes that inherited it would read every
    // `kill(2)` from that pid as a tree-wide stop and not pass it on.
    // `ah_proc_contain::walk::TREE_SIGNAL_SENDER_ENV`, spelled out because
    // that module is Unix-only; a test pins the two.
    "AH_TREE_SIGNAL_SENDER",
];

/// Spell `project_path` exactly the way Gemini CLI keys its project registry
/// and its per-project `.project_root` ownership marker.
///
/// Gemini CLI's `ProjectRegistry` runs every project path through its own
/// `normalizePath()` method before using it as a `~/.gemini/projects.json` key,
/// as the content of `~/.gemini/tmp/<slug>/.project_root`, and as the content of
/// `~/.gemini/history/<slug>/.project_root`. Verified first-hand against the
/// bundled `@google/gemini-cli` sources — byte-identical in 0.43.0, 0.45.3,
/// 0.47.0, 0.49.0 and 0.50.0 (`packages/core/src/config/projectRegistry.ts`):
///
/// ```js
/// normalizePath(projectPath) {
///   let resolved = path.resolve(projectPath);
///   if (os.platform() === "win32") {
///     resolved = resolved.toLowerCase();
///   }
///   return resolved;
/// }
/// ```
///
/// So on **Windows** the registry key is the **case-folded** absolute path — a
/// fourth spelling on top of the three this repo already has to keep straight
/// (`\\?\C:\…` from `std::fs::canonicalize`, `C:\…` from `dunce::canonicalize`,
/// and the `C:/…` POSIX-separator form Claude Code persists). Looking a
/// workspace up with any other spelling silently misses, which reads as "Gemini
/// never registered this project" rather than as a key-spelling bug. See
/// `ah_agents::claude::claude_project_key` for the same hazard on the Claude
/// side.
///
/// Two traps this function exists to keep everyone out of:
///
/// 1. **macOS does NOT fold.** The registry's method tests `win32` only. Gemini
///    *does* carry a second, free `normalizePath()` in
///    `packages/core/src/utils/paths.ts` that folds on `win32 || darwin` (and
///    rewrites `\` to `/`), but that one drives workspace-trust checks — it is
///    NOT what keys the registry. Folding on macOS would desync AH's pre-seeded
///    registry from what gemini looks up, which is the same class of bug as not
///    folding on Windows.
/// 2. **This is not the spelling gemini hashes.** A session transcript's
///    `projectHash` is `sha256(Storage.getProjectRoot())` over the
///    *un-normalized* cwd, i.e. the real-cased path. See
///    `ah_agents::gemini_session::GeminiSessionWriter::project_hash`.
///
/// Gemini applies `path.resolve` (make absolute against the process cwd), not a
/// realpath. `dunce::canonicalize` is used here because the caller's spelling of
/// an already-absolute path is what varies in practice: POSIX `getcwd(3)` — and
/// therefore Node's `process.cwd()` — hands gemini a symlink-resolved path, and
/// on Windows the fold makes any residual case difference moot. A path that
/// cannot be canonicalized (it may not exist yet) falls back to its own
/// spelling, so this is always defined.
pub fn gemini_project_key(project_path: &Path) -> String {
    let absolute = dunce::canonicalize(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    let key = absolute.to_string_lossy().into_owned();
    if cfg!(windows) {
        // Rust's `str::to_lowercase` performs the same locale-independent
        // Unicode default case conversion as JavaScript's `String#toLowerCase`.
        key.to_lowercase()
    } else {
        key
    }
}

/// Claude Code caps a project directory name at this many characters; a
/// longer name is truncated and suffixed with a hash of the path
/// ([`claude_project_dir_name`]).
pub const CLAUDE_MAX_PROJECT_DIR_NAME_LEN: usize = 200;

/// Claude Code's per-project directory name (its "slug") for `project_path`.
///
/// Claude Code stores a session as
/// `$CLAUDE_CONFIG_DIR/projects/<slug>/<session-id>.jsonl` (`CLAUDE_CONFIG_DIR`
/// defaults to `~/.claude`). The slug replaces every UTF-16 code unit of the
/// path outside `[A-Za-z0-9]` with `-` (`path.replace(/[^a-zA-Z0-9]/g, "-")`
/// in the CLI): `/home/u/my.repo` becomes `-home-u-my-repo`, `é` becomes one
/// `-`, and a character outside the Basic Multilingual Plane (a surrogate
/// pair in JavaScript) becomes two.
///
/// A slug longer than [`CLAUDE_MAX_PROJECT_DIR_NAME_LEN`] is cut to that
/// length and suffixed with `-` and the path's hash: the 32-bit Java-style
/// string hash (`h = h * 31 + unit`, wrapping) over the path's UTF-16 code
/// units, its absolute value written in base 36. That rule was confirmed
/// against Claude Code 2.1.300, which stored working directories of 259 and
/// 344 UTF-16 units under the directory names this function produces.
///
/// This is a pure string function and does not canonicalize: Claude Code
/// derives the slug from its process working directory, which the kernel
/// reports with symlinks resolved, so pass the canonical path
/// (`ah_agents::claude_code::session_store::claude_project_dir_for_cwd` does).
///
/// It is not the key of Claude Code's trust configuration in `.claude.json`
/// (`ah_agents::claude::claude_project_key`, the raw path). It is the one
/// implementation of the slug: `ah_agents::claude_code::session_store` and the
/// Claude Code session writer's storage pattern call it.
pub fn claude_project_dir_name(project_path: &Path) -> String {
    let text = project_path.to_string_lossy();
    let slug: String = text
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() => char::from(byte),
            _ => '-',
        })
        .collect();
    if slug.len() <= CLAUDE_MAX_PROJECT_DIR_NAME_LEN {
        return slug;
    }
    // `slug` is ASCII, so byte and character offsets agree.
    format!(
        "{}-{}",
        &slug[..CLAUDE_MAX_PROJECT_DIR_NAME_LEN],
        java_string_hash_base36(&text)
    )
}

/// JavaScript's `Math.abs(hash).toString(36)` of the 32-bit Java-style string
/// hash over UTF-16 code units, which Claude Code appends to a truncated slug.
fn java_string_hash_base36(text: &str) -> String {
    let hash = text.encode_utf16().fold(0i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    });
    // `unsigned_abs` keeps `i32::MIN` exact, as `Math.abs` on a double does.
    let mut value = hash.unsigned_abs();
    if value == 0 {
        return "0".to_string();
    }
    let mut digits = Vec::new();
    while value > 0 {
        let digit = (value % 36) as u8;
        digits.push(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
        value /= 36;
    }
    digits.reverse();
    String::from_utf8(digits).expect("base-36 digits are ASCII")
}

/// Qwen Code's per-project directory name for `project_path`
/// (`~/.qwen/projects/<name>/chats/<session-id>.jsonl`): every character
/// outside `[A-Za-z0-9]` becomes `-` (qwen's `sanitizeCwd`), as
/// `ah_agents::qwen_session` derives it. Claude Code's length cap
/// ([`claude_project_dir_name`]) was measured against Claude Code only and is
/// not assumed for Qwen Code.
pub fn qwen_project_dir_name(project_path: &Path) -> String {
    project_path
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Grok Build's per-project directory name for `project_path`
/// (`$GROK_HOME/sessions/<name>/<session-id>/`): the absolute path,
/// percent-encoded byte by byte outside the URL-unreserved set, so `/` becomes
/// `%2F` (docs/research/Grok-Session-File-Format.md, "CWD encoding"). A
/// relative path is taken against the process working directory.
pub fn grok_project_dir_name(project_path: &Path) -> String {
    let absolute = if project_path.is_absolute() {
        project_path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(project_path)
    };

    absolute
        .to_string_lossy()
        .as_bytes()
        .iter()
        .map(|byte| match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (*byte as char).to_string()
            }
            b'/' => "%2F".to_string(),
            other => format!("%{other:02X}"),
        })
        .collect()
}

/// Where Claude Code, running with `HOME=home` in `project_path`, finds the
/// session `session_id`, so that `claude --resume <session_id>` resumes it.
pub fn claude_project_session_path(home: &Path, project_path: &Path, session_id: &str) -> PathBuf {
    home.join(".claude")
        .join("projects")
        .join(claude_project_dir_name(project_path))
        .join(format!("{session_id}.jsonl"))
}

/// Filename of goose's single SQLite session store. Goose only resumes from a
/// file with exactly this name inside [`goose_sessions_dir`].
pub const GOOSE_SESSIONS_DB_FILE: &str = "sessions.db";

/// Goose's highest-precedence path override.
///
/// Goose 1.28 checks this before resolving any platform home/XDG directory.
/// An inherited developer value would therefore defeat an otherwise complete
/// isolated `HOME` setup. Launchers that intend to isolate Goose must remove
/// this variable after applying caller-provided environment overrides.
pub const GOOSE_PATH_ROOT_ENV_VAR: &str = "GOOSE_PATH_ROOT";

/// Private explicit path root used by launch surfaces that cannot portably
/// remove environment variables from a serialized child command.
///
/// Goose maps this root to `<root>/{config,data,state}`. Overriding an inherited
/// `GOOSE_PATH_ROOT` with this launch-local value is equivalent to removing it
/// for isolation purposes, while remaining representable as a cross-platform
/// `KEY=VALUE` child-environment override.
pub fn goose_isolated_path_root(home: &Path) -> PathBuf {
    home.join(".goose-path-root")
}

/// Trailing path fragment identifying goose's data directory on Windows
/// (`%APPDATA%\Block\goose\data`), expressed with `/` separators.
///
/// Exposed for *path classification* (deciding whether an arbitrary path looks
/// like a goose session file), where the `%APPDATA%` prefix is unknown and the
/// platform of the machine that produced the path may not be the current one.
pub const GOOSE_WINDOWS_DATA_DIR_SUFFIX: &str = "Block/goose/data";

/// Trailing path fragment identifying goose's data directory on unix
/// (`~/.local/share/goose`), expressed with `/` separators. See
/// [`GOOSE_WINDOWS_DATA_DIR_SUFFIX`] for why both are exposed.
pub const GOOSE_POSIX_DATA_DIR_SUFFIX: &str = ".local/share/goose";

/// Goose's data directory relative to a home directory, for the current
/// platform.
///
/// * Windows: `AppData/Roaming/Block/goose/data`
/// * unix: `.local/share/goose`
pub fn goose_data_dir_relative() -> PathBuf {
    if cfg!(windows) {
        PathBuf::from("AppData")
            .join("Roaming")
            .join("Block")
            .join("goose")
            .join("data")
    } else {
        PathBuf::from(".local").join("share").join("goose")
    }
}

/// Goose's session-store directory relative to a home directory, for the
/// current platform. See [`goose_data_dir_relative`].
pub fn goose_sessions_dir_relative() -> PathBuf {
    goose_data_dir_relative().join("sessions")
}

/// Goose's log directory relative to a home directory, for the current
/// platform.
///
/// On Windows `etcetera`'s strategy has no state directory, so goose keeps its
/// CLI logs beside the session store under the data dir
/// (`%APPDATA%\Block\goose\data\logs`). On unix they live under
/// `$XDG_STATE_HOME/goose/logs` (default `~/.local/state/goose/logs`).
pub fn goose_logs_dir_relative() -> PathBuf {
    if cfg!(windows) {
        goose_data_dir_relative().join("logs")
    } else {
        PathBuf::from(".local").join("state").join("goose").join("logs")
    }
}

/// Goose's data directory inside `home`.
pub fn goose_data_dir(home: &Path) -> PathBuf {
    home.join(goose_data_dir_relative())
}

/// Goose's session-store directory inside `home` — the directory that holds
/// [`GOOSE_SESSIONS_DB_FILE`] and any legacy per-session `*.jsonl` files.
pub fn goose_sessions_dir(home: &Path) -> PathBuf {
    home.join(goose_sessions_dir_relative())
}

/// Goose's SQLite session store inside `home`.
pub fn goose_sessions_db_path(home: &Path) -> PathBuf {
    goose_sessions_dir(home).join(GOOSE_SESSIONS_DB_FILE)
}

/// Goose's log directory inside `home`.
pub fn goose_logs_dir(home: &Path) -> PathBuf {
    home.join(goose_logs_dir_relative())
}

/// Goose's data directory below an explicit platform data-home root.
///
/// `data_home` is whatever the current platform's `etcetera` strategy anchors
/// on: `$XDG_DATA_HOME` on unix, `%APPDATA%` on Windows. Use this when the
/// child environment publishes that root directly; use [`goose_data_dir`] when
/// only the home directory is known.
pub fn goose_data_dir_under_data_home(data_home: &Path) -> PathBuf {
    if cfg!(windows) {
        data_home.join("Block").join("goose").join("data")
    } else {
        data_home.join("goose")
    }
}

/// Goose's session-store directory below an explicit platform data-home root.
/// See [`goose_data_dir_under_data_home`].
pub fn goose_sessions_dir_under_data_home(data_home: &Path) -> PathBuf {
    goose_data_dir_under_data_home(data_home).join("sessions")
}

/// Goose's session-store directory below an explicit `GOOSE_PATH_ROOT`.
///
/// Unlike a platform data-home, Goose itself appends the `data` directory to
/// this root before appending `sessions`.
pub fn goose_sessions_dir_under_path_root(path_root: &Path) -> PathBuf {
    path_root.join("data").join("sessions")
}

/// Goose's SQLite store below an explicit `GOOSE_PATH_ROOT`.
pub fn goose_sessions_db_path_under_path_root(path_root: &Path) -> PathBuf {
    goose_sessions_dir_under_path_root(path_root).join(GOOSE_SESSIONS_DB_FILE)
}

/// Name of goose's YAML configuration file.
pub const GOOSE_CONFIG_FILE: &str = "config.yaml";

/// Goose's configuration directory below an explicit `GOOSE_PATH_ROOT`.
///
/// Goose appends `config` to the path root, exactly as it appends `data` for the
/// session store. Confirmed against goose 1.41.0 (`goose info` prints
/// `Config dir: <GOOSE_PATH_ROOT>\config`).
pub fn goose_config_dir_under_path_root(path_root: &Path) -> PathBuf {
    path_root.join("config")
}

/// Goose's `config.yaml` below an explicit `GOOSE_PATH_ROOT`.
/// See [`goose_config_dir_under_path_root`].
pub fn goose_config_path_under_path_root(path_root: &Path) -> PathBuf {
    goose_config_dir_under_path_root(path_root).join(GOOSE_CONFIG_FILE)
}

/// Name of the environment variable whose value is goose's platform data-home
/// root: `XDG_DATA_HOME` on unix, `APPDATA` on Windows.
///
/// Goose ignores `XDG_DATA_HOME` on Windows, so consumers that redirect (or
/// read back) goose's store through the environment must use this rather than
/// assuming XDG.
pub fn goose_data_home_env_var() -> &'static str {
    if cfg!(windows) {
        "APPDATA"
    } else {
        "XDG_DATA_HOME"
    }
}

/// Environment values that make Goose's platform directory resolution
/// hermetic below `home`.
///
/// The complete set is returned on every platform. That keeps launch code
/// portable and prevents an inherited `XDG_DATA_HOME`, `%APPDATA%`, or
/// `%USERPROFILE%` from winning when the same command is moved between hosts.
/// Callers must also remove [`GOOSE_PATH_ROOT_ENV_VAR`], whose precedence is
/// higher than all of these variables in current Goose.
///
/// `XDG_CACHE_HOME` is not among them. Goose's configuration, sessions and logs
/// live under the config, data and state roots above, and the commands its
/// developer extension runs must reuse the developer's build caches
/// (specs/Credentials-Management.md § "Developer Caches In An AH-Managed
/// Home").
pub fn goose_isolated_home_env(home: &Path) -> Vec<(&'static str, PathBuf)> {
    vec![
        ("HOME", home.to_path_buf()),
        ("USERPROFILE", home.to_path_buf()),
        ("XDG_CONFIG_HOME", home.join(".config")),
        ("XDG_DATA_HOME", home.join(".local").join("share")),
        ("XDG_STATE_HOME", home.join(".local").join("state")),
        ("APPDATA", home.join("AppData").join("Roaming")),
        ("LOCALAPPDATA", home.join("AppData").join("Local")),
    ]
}

/// Name of OpenCode's directory below a data home (see the module docs).
pub const OPENCODE_APP_DIR_NAME: &str = "opencode";

/// The environment variable that relocates OpenCode's data home, on every
/// platform.
pub const OPENCODE_DATA_HOME_ENV_VAR: &str = "XDG_DATA_HOME";

/// The Windows variable whose directory conventionally serves as
/// `XDG_DATA_HOME` there (see the module docs).
pub const WINDOWS_LOCAL_APP_DATA_ENV_VAR: &str = "LOCALAPPDATA";

/// OpenCode's default data directory relative to a home directory:
/// `.local/share/opencode` on every platform.
pub fn opencode_data_dir_relative() -> PathBuf {
    PathBuf::from(".local").join("share").join(OPENCODE_APP_DIR_NAME)
}

/// Windows' default `%LOCALAPPDATA%` relative to a home directory.
pub fn windows_local_app_data_relative() -> PathBuf {
    PathBuf::from("AppData").join("Local")
}

/// OpenCode's data directory below an explicit data home (`$XDG_DATA_HOME`).
pub fn opencode_data_dir_under_data_home(data_home: &Path) -> PathBuf {
    data_home.join(OPENCODE_APP_DIR_NAME)
}

/// A base directory taken from an environment value (`XDG_DATA_HOME`,
/// `LOCALAPPDATA`), or `None` when the value cannot serve as one.
///
/// An unset or empty value is `None`, as OpenCode treats it (`||` on an empty
/// string). A relative value (`data`, or `C:data` on Windows) is also `None`:
/// OpenCode would resolve it against its own working directory, which a
/// reader cannot know, and the XDG Base Directory Specification calls it
/// invalid. Callers then fall back to the home-derived default. A rooted value
/// is kept, including Windows' drive-relative `\data`, which Node and Rust
/// both resolve on the current drive.
pub fn rooted_env_dir(value: Option<&OsStr>) -> Option<PathBuf> {
    let value = value.filter(|value| !value.is_empty())?;
    let path = PathBuf::from(value);
    path.has_root().then_some(path)
}

/// The data directory OpenCode itself uses for a user whose home is `home`
/// and whose `XDG_DATA_HOME` is `xdg_data_home`: where a writer must put a
/// store for that OpenCode to read it.
pub fn opencode_data_dir(home: &Path, xdg_data_home: Option<&OsStr>) -> PathBuf {
    rooted_env_dir(xdg_data_home)
        .map(|data_home| opencode_data_dir_under_data_home(&data_home))
        .unwrap_or_else(|| home.join(opencode_data_dir_relative()))
}

/// [`opencode_data_dir`] for this process's `XDG_DATA_HOME`.
pub fn opencode_data_dir_for_current_env(home: &Path) -> PathBuf {
    opencode_data_dir(
        home,
        std::env::var_os(OPENCODE_DATA_HOME_ENV_VAR).as_deref(),
    )
}

/// Every directory that may hold an OpenCode store of the user whose home is
/// `home`, most current first, without duplicate spellings: what a reader of
/// whole stores (the import's audit, discovery) must read.
///
/// `env` looks up an environment variable; pass `|_| None` to read `home`
/// alone, as if no variable were set (`ah session-file audit --root`). The
/// directories are:
///
/// 1. `$XDG_DATA_HOME/opencode`, when `XDG_DATA_HOME` is a rooted path
///    ([`rooted_env_dir`]): the directory OpenCode uses now;
/// 2. `<home>/.local/share/opencode`: OpenCode's default on every platform;
/// 3. on Windows only, `%LOCALAPPDATA%\opencode` (`LOCALAPPDATA` when it is a
///    rooted path, else `<home>\AppData\Local`): the store of an OpenCode
///    that ran with `XDG_DATA_HOME` set to `%LOCALAPPDATA%`, the conventional
///    Windows value, read even when the reader's environment lacks it.
///
/// Two entries can still name one directory through a link or a different
/// letter case; a reader that must not count a store twice compares the
/// canonical paths of the directories that exist.
pub fn opencode_data_dir_candidates(
    home: &Path,
    env: impl Fn(&str) -> Option<OsString>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    let mut push = |dir: PathBuf| {
        if !candidates.contains(&dir) {
            candidates.push(dir);
        }
    };
    if let Some(data_home) = rooted_env_dir(env(OPENCODE_DATA_HOME_ENV_VAR).as_deref()) {
        push(opencode_data_dir_under_data_home(&data_home));
    }
    push(home.join(opencode_data_dir_relative()));
    if cfg!(windows) {
        let local_app_data = rooted_env_dir(env(WINDOWS_LOCAL_APP_DATA_ENV_VAR).as_deref())
            .unwrap_or_else(|| home.join(windows_local_app_data_relative()));
        push(opencode_data_dir_under_data_home(&local_app_data));
    }
    candidates
}

/// [`opencode_data_dir_candidates`] for this process's environment.
pub fn opencode_data_dir_candidates_for_current_env(home: &Path) -> Vec<PathBuf> {
    opencode_data_dir_candidates(home, |variable| std::env::var_os(variable))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The launch's daemon coordinates the ACP wrapper is handed for its
    /// daemon-client route are the wrapper's, never the delegated agent's:
    /// `ah agent start` scrubs `AH_HOME` and `AH_DAEMON_*` so an untrusted
    /// agent cannot name Agent Harbor's state, and the variables that carry
    /// them past that scrub must not reopen it.
    ///
    /// @tag unit
    /// @spec specs/ACP.md#which-daemon-a-recorded-launch-reports-to
    #[test]
    #[serial_test::parallel(env)]
    fn the_acp_client_daemon_never_reaches_an_acp_agent() {
        for key in crate::task_manager_wire::AcpClientDaemon::ENV_KEYS {
            assert!(
                ACP_AGENT_FORBIDDEN_ENV_KEYS.contains(&key),
                "{key} must be stripped from ACP agents"
            );
        }
    }

    /// The command supervisor's pid, named to the launch it starts on macOS
    /// (`ah_proc_contain::walk::TREE_SIGNAL_SENDER_ENV`), is control-plane
    /// state of that one hop: an ACP vendor agent that inherited it would
    /// make every `ah` launch it runs read a `kill(2)` from that pid as a
    /// tree-wide stop and not pass it on. Both the ACP client's override
    /// filter and the vendor spawn strip the keys listed here
    /// (`ah_agents::agent_init`'s vendor-environment regression iterates
    /// them), so the key must be listed, spelled as the supervisor exports it.
    ///
    /// @tag inbox-prioritization
    /// @tag unit
    /// @spec specs/CLI/server.md#signals-and-exit-status
    #[cfg(unix)]
    #[test]
    #[serial_test::parallel(env)]
    fn the_tree_signal_sender_never_reaches_an_acp_agent() {
        assert!(
            ACP_AGENT_FORBIDDEN_ENV_KEYS.contains(&ah_proc_contain::walk::TREE_SIGNAL_SENDER_ENV),
            "{} must be stripped from ACP agents",
            ah_proc_contain::walk::TREE_SIGNAL_SENDER_ENV
        );
    }

    /// Normalize to `/` so one expectation can describe both separators.
    fn norm(path: &Path) -> String {
        path.to_string_lossy().replace('\\', "/")
    }

    #[test]
    #[serial_test::parallel(env)]
    fn java_hash_matches_javascript() {
        assert_eq!(java_string_hash_base36(""), "0");
        assert_eq!(java_string_hash_base36("a"), "2p");
        // "hello".hashCode() == 99162322 in Java; base 36 "1n1e4y".
        assert_eq!(java_string_hash_base36("hello"), "1n1e4y");
        // A negative hash takes its absolute value: "polygenelubricants"
        // hashes to i32::MIN, whose absolute value is 2^31 = "zik0zk".
        assert_eq!(java_string_hash_base36("polygenelubricants"), "zik0zk");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn claude_project_dir_name_matches_claude_code_for_a_long_non_ascii_path() {
        // Claude Code 2.1.300, run (with a temporary CLAUDE_CONFIG_DIR and the
        // API pointed at a closed local port) in this 344-unit directory,
        // created the project directory asserted here.
        let path = format!(
            "/private/tmp/claude-508/-Users-zahary-ah-session-migration/\
             7a51eb70-6fb9-442d-9b57-8c56e676e5ad/scratchpad/slugcheck/w/{}/x_y.z/{}/\u{fc}n\u{ef}/end",
            "Zq9".repeat(40),
            "long dir ".repeat(10)
        );
        assert_eq!(path.encode_utf16().count(), 344);
        assert_eq!(
            claude_project_dir_name(Path::new(&path)),
            "-private-tmp-claude-508--Users-zahary-ah-session-migration-\
             7a51eb70-6fb9-442d-9b57-8c56e676e5ad-scratchpad-slugcheck-w-\
             Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9Zq9-inb45a"
        );
        // Qwen Code's name is not capped.
        assert_eq!(qwen_project_dir_name(Path::new(&path)).len(), 344);
        assert_eq!(qwen_project_dir_name(Path::new("/a/b.c")), "-a-b-c");
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_paths_follow_the_platform_strategy() {
        let home = Path::new("/home/user");
        let sessions = norm(&goose_sessions_dir(home));
        let db = norm(&goose_sessions_db_path(home));

        if cfg!(windows) {
            assert_eq!(
                sessions, "/home/user/AppData/Roaming/Block/goose/data/sessions",
                "Windows goose store must follow etcetera's Windows strategy"
            );
        } else {
            assert_eq!(
                sessions, "/home/user/.local/share/goose/sessions",
                "unix goose store must stay on the XDG layout"
            );
        }
        assert_eq!(db, format!("{sessions}/sessions.db"));
        assert!(norm(&goose_data_dir(home)).ends_with(if cfg!(windows) {
            GOOSE_WINDOWS_DATA_DIR_SUFFIX
        } else {
            GOOSE_POSIX_DATA_DIR_SUFFIX
        }));
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_data_home_root_matches_home_derivation() {
        let home = Path::new("/home/user");
        let data_home = if cfg!(windows) {
            home.join("AppData").join("Roaming")
        } else {
            home.join(".local").join("share")
        };
        assert_eq!(
            goose_sessions_dir_under_data_home(&data_home),
            goose_sessions_dir(home),
            "the data-home and home derivations must agree"
        );
        assert_eq!(
            goose_data_home_env_var(),
            if cfg!(windows) {
                "APPDATA"
            } else {
                "XDG_DATA_HOME"
            }
        );
    }

    /// The Gemini registry key folds case on Windows and ONLY on Windows.
    ///
    /// Regression: the session forker used the project path verbatim on every
    /// platform, on the belief that gemini keys `projects.json` by the exact
    /// project-root string. It does not — `ProjectRegistry.normalizePath()`
    /// lower-cases on `win32`, so a real-cased pre-seeded key is one gemini
    /// never looks up and `--resume <id>` misses. The mirror-image mistake is
    /// just as bad: gemini's registry does NOT fold on macOS (only the unrelated
    /// workspace-trust helper in `utils/paths.ts` does), so folding everywhere
    /// case-insensitive would break resume on macOS instead.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_project_key_folds_case_on_windows_only() {
        let dir = tempfile::tempdir().expect("temp dir");
        // A mixed-case leaf whose folding is observable, and which contains no
        // characters that any platform would rewrite.
        let workspace = dir.path().join("MiXeD-Case-Gemini-Workspace");
        std::fs::create_dir_all(&workspace).expect("create workspace");

        // The un-folded baseline: gemini's `path.resolve`, which on the caller's
        // side is a canonicalization that leaves the real casing intact.
        let real_cased = dunce::canonicalize(&workspace)
            .expect("canonicalize workspace")
            .to_string_lossy()
            .into_owned();
        assert!(
            real_cased.contains("MiXeD-Case-Gemini-Workspace"),
            "the fixture must keep a mixed-case component to be meaningful: {real_cased}"
        );

        let key = gemini_project_key(&workspace);
        if cfg!(windows) {
            assert_eq!(
                key,
                real_cased.to_lowercase(),
                "Windows gemini keys projects.json by the case-folded path"
            );
            assert_ne!(
                key, real_cased,
                "a verbatim key is the spelling gemini never looks up on Windows"
            );
        } else {
            assert_eq!(
                key, real_cased,
                "off Windows gemini's ProjectRegistry.normalizePath is the identity — \
                 folding on macOS would desync the registry just as badly"
            );
        }

        // Idempotent, exactly as gemini relies on when it re-normalizes the
        // `.project_root` marker text it just read back off disk.
        assert_eq!(
            gemini_project_key(Path::new(&key)),
            key,
            "normalizing an already-normalized key must be a no-op"
        );
    }

    /// A path that does not exist still yields a usable key rather than
    /// panicking or emptying out — the forker computes the key for a workspace
    /// whose directory may not be materialized yet.
    #[test]
    #[serial_test::parallel(env)]
    fn gemini_project_key_falls_back_when_canonicalization_fails() {
        let missing = if cfg!(windows) {
            PathBuf::from(r"C:\ah-does-not-exist\Gemini Workspace")
        } else {
            PathBuf::from("/ah-does-not-exist/Gemini Workspace")
        };
        let key = gemini_project_key(&missing);
        let expected = missing.to_string_lossy().into_owned();
        let expected = if cfg!(windows) {
            expected.to_lowercase()
        } else {
            expected
        };
        assert_eq!(key, expected);
    }

    #[test]
    #[serial_test::parallel(env)]
    fn goose_relative_paths_are_relative() {
        for relative in [
            goose_data_dir_relative(),
            goose_sessions_dir_relative(),
            goose_logs_dir_relative(),
        ] {
            assert!(
                relative.is_relative(),
                "{} must be joinable onto any home",
                relative.display()
            );
        }
    }

    /// A per-test log of the OpenCode path resolutions, under
    /// `target/test-logs/agent-paths/`. Its path and size are printed only
    /// when the test fails.
    struct PathsLog {
        path: PathBuf,
        text: String,
    }

    impl PathsLog {
        fn new(name: &str) -> Self {
            let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target/test-logs/agent-paths")
                .join(uuid::Uuid::new_v4().to_string())
                .join(format!("{name}.log"));
            Self {
                path,
                text: String::new(),
            }
        }

        fn record(&mut self, what: &str, value: &impl std::fmt::Debug) {
            self.text.push_str(&format!("{what}: {value:?}\n"));
        }
    }

    impl Drop for PathsLog {
        // Test-only failure diagnostics, printed to the captured test stderr.
        #[allow(clippy::disallowed_methods)]
        fn drop(&mut self) {
            let written = self
                .path
                .parent()
                .map_or(Ok(()), std::fs::create_dir_all)
                .and_then(|()| std::fs::write(&self.path, &self.text));
            if std::thread::panicking() {
                match written {
                    Ok(()) => eprintln!(
                        "agent-paths log: {} ({} bytes)",
                        self.path.display(),
                        self.text.len()
                    ),
                    Err(error) => eprintln!("cannot write {}: {error}", self.path.display()),
                }
            }
        }
    }

    /// An absolute path on the current platform (`C:\…` on Windows, where
    /// `/…` is not absolute).
    fn absolute(tail: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!(r"C:\{}", tail.replace('/', r"\")))
        } else {
            PathBuf::from(format!("/{tail}"))
        }
    }

    /// An environment of `vars` alone.
    fn env_of(vars: &[(&str, &OsStr)]) -> impl Fn(&str) -> Option<OsString> {
        let vars: Vec<(String, OsString)> = vars
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_os_string()))
            .collect();
        move |name| {
            vars.iter()
                .find(|(candidate, _)| candidate == name)
                .map(|(_, value)| value.clone())
        }
    }

    /// With no variable set, OpenCode's data directory is
    /// `~/.local/share/opencode` on every platform (it has no Windows or macOS
    /// default of its own); on Windows the readers also look at
    /// `%LOCALAPPDATA%\opencode`, defaulting `%LOCALAPPDATA%` to
    /// `<home>\AppData\Local`.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_data_dir_is_the_xdg_default_on_every_platform() {
        let mut log = PathsLog::new("opencode_data_dir_is_the_xdg_default_on_every_platform");
        let home = absolute("home/user");
        let xdg_default = home.join(".local").join("share").join("opencode");
        assert_eq!(opencode_data_dir(&home, None), xdg_default);
        assert_eq!(home.join(opencode_data_dir_relative()), xdg_default);

        let candidates = opencode_data_dir_candidates(&home, |_| None);
        log.record("candidates", &candidates);
        let mut expected = vec![xdg_default];
        if cfg!(windows) {
            expected.push(home.join("AppData").join("Local").join("opencode"));
        }
        assert_eq!(candidates, expected);
    }

    /// An absolute `XDG_DATA_HOME` is where OpenCode writes now: the writer's
    /// directory and the readers' first candidate. The default stays a
    /// candidate, since a store written before the variable was set is still
    /// there.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_xdg_data_home_override_comes_first() {
        let mut log = PathsLog::new("opencode_xdg_data_home_override_comes_first");
        let home = absolute("home/user");
        let data_home = absolute("srv/data");
        let env = env_of(&[(OPENCODE_DATA_HOME_ENV_VAR, data_home.as_os_str())]);
        assert_eq!(
            opencode_data_dir(&home, env(OPENCODE_DATA_HOME_ENV_VAR).as_deref()),
            data_home.join("opencode")
        );
        let candidates = opencode_data_dir_candidates(&home, &env);
        log.record("candidates", &candidates);
        assert_eq!(candidates[0], data_home.join("opencode"));
        assert_eq!(candidates[1], home.join(".local/share/opencode"));
        assert_eq!(candidates.len(), if cfg!(windows) { 3 } else { 2 });
    }

    /// An empty `XDG_DATA_HOME` is unset to OpenCode (`||`), and a relative
    /// one names a directory relative to OpenCode's own working directory,
    /// which no reader knows: both fall back to the default, and neither
    /// becomes a candidate relative to the reader's working directory.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_ignores_an_empty_or_relative_xdg_data_home() {
        let mut log = PathsLog::new("opencode_ignores_an_empty_or_relative_xdg_data_home");
        let home = absolute("home/user");
        let unset = opencode_data_dir_candidates(&home, |_| None);
        for value in ["", "relative/data", " ", "C:data"] {
            let value = OsStr::new(value);
            assert_eq!(
                opencode_data_dir(&home, Some(value)),
                home.join(".local/share/opencode"),
                "XDG_DATA_HOME={value:?}"
            );
            let candidates =
                opencode_data_dir_candidates(&home, env_of(&[(OPENCODE_DATA_HOME_ENV_VAR, value)]));
            log.record(&format!("candidates for {value:?}"), &candidates);
            assert_eq!(candidates, unset, "XDG_DATA_HOME={value:?}");
        }
    }

    /// Windows: `LOCALAPPDATA` places the third candidate (a relative value
    /// falls back to `<home>\AppData\Local`), and eli-pc's setting, where
    /// `XDG_DATA_HOME` IS `%LOCALAPPDATA%`, lists that directory once.
    /// Elsewhere `LOCALAPPDATA` means nothing.
    #[test]
    #[serial_test::parallel(env)]
    fn opencode_local_app_data_candidate_is_windows_only_and_listed_once() {
        let mut log =
            PathsLog::new("opencode_local_app_data_candidate_is_windows_only_and_listed_once");
        let home = absolute("home/user");
        let local = absolute("profiles/user/AppData/Local");
        let candidates = opencode_data_dir_candidates(
            &home,
            env_of(&[(WINDOWS_LOCAL_APP_DATA_ENV_VAR, local.as_os_str())]),
        );
        log.record("LOCALAPPDATA only", &candidates);
        if cfg!(windows) {
            assert_eq!(
                candidates,
                vec![home.join(".local/share/opencode"), local.join("opencode")]
            );
        } else {
            assert_eq!(candidates, vec![home.join(".local/share/opencode")]);
        }

        let relative = opencode_data_dir_candidates(
            &home,
            env_of(&[(WINDOWS_LOCAL_APP_DATA_ENV_VAR, OsStr::new("AppData"))]),
        );
        log.record("relative LOCALAPPDATA", &relative);
        assert_eq!(relative, opencode_data_dir_candidates(&home, |_| None));

        let same = opencode_data_dir_candidates(
            &home,
            env_of(&[
                (OPENCODE_DATA_HOME_ENV_VAR, local.as_os_str()),
                (WINDOWS_LOCAL_APP_DATA_ENV_VAR, local.as_os_str()),
            ]),
        );
        log.record("XDG_DATA_HOME = LOCALAPPDATA", &same);
        assert_eq!(
            same,
            vec![local.join("opencode"), home.join(".local/share/opencode")],
            "the override is listed once, first"
        );
    }
}
