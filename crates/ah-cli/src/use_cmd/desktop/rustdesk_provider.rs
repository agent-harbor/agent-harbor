// Copyright 2025 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

//! Baseline RustDesk remote-view provider.
//!
//! Manages a real RustDesk host process for a single desktop session against
//! self-hosted server components (hbbs + hbbr), implementing the
//! provider-neutral [`RemoteViewOperations`] contract from
//! `ah_domain_types::remote_view`.
//!
//! # What this provider actually does
//!
//! `start` spawns the RustDesk host binary detached into its own session
//! (`setsid`), captures the **real** child PID, and then gates success on the
//! child still being alive after a short settle window. A host that dies on
//! startup — a missing relay, a bad password, an unsupported platform — is
//! reported as an error rather than as `Connected`, because the CLI persists
//! this status into the session-scoped surface registry and a viewer would
//! otherwise be pointed at nothing.
//!
//! `stop` terminates the child (SIGTERM, then SIGKILL after a grace period)
//! and **reaps** it, so the PID is released rather than left as a zombie that
//! a liveness probe would still report as running.
//!
//! [`RemoteViewOperations::pids`] returns the PIDs of the host children this
//! provider spawned and has not reaped — see the method for why that is a
//! record of what was spawned rather than a liveness probe. The CLI persists
//! them so a later `stop` — a different `ah` process that did not spawn the
//! host — can terminate a detached host it does not own as a child. There is
//! deliberately no sentinel/placeholder PID anywhere in this file: a status
//! reporting `Connected` must correspond to a process that exists.
//!
//! # How a headless RustDesk host is actually configured
//!
//! Everything below was read out of upstream RustDesk at tag **`1.4.6`** — the
//! version this repo's `flake.lock` pins. The lock's root `nixpkgs` *follows*
//! `nixos-modules/nixpkgs-unstable`, rev
//! `549bd84d6279f9852cae6225e372cc67fb91a4c1`; `nix eval
//! github:NixOS/nixpkgs/549bd84d6279…#rustdesk.src.rev` is `refs/tags/1.4.6`,
//! and `nix/package-sets/computer-use.nix` takes `pkgs.rustdesk` unoverridden.
//! (Resolving a bare `nixpkgs#rustdesk` instead answers whatever a developer's
//! *flake registry* points at, not this tree's lock, and that is how an earlier
//! draft of these notes came to be anchored to the wrong version.) The matching
//! `libs/hbb_common` submodule is `48c37de3e6c4e399af6f51ca20e8e3e1fd037976`.
//!
//! These notes replace an earlier, unmeasured guess (`--server <endpoint>
//! --password <token>` plus `RENDEZVOUS_SERVER`/`RELAY_SERVER` in the
//! environment) that this provider inherited; **every clause of that guess was
//! wrong**, and none of it needed a Linux host to disprove:
//!
//! - `--server` is matched as `args[0]` and **consumes no operand**
//!   (`src/core_main.rs:374`-`:399`); it means *"be the host"*, sitting beside
//!   `--service`/`--tray`, and runs `start_server(true, false)` →
//!   `RendezvousMediator::start_all()` (`src/server.rs:576`, `:612`). An
//!   endpoint written after it is simply an unread `args[1]`.
//! - `--password` as `args[0]` (`src/core_main.rs:414`-`:434`) is the
//!   *set-the-password-and-exit* command. It requires `is_installed() &&
//!   is_root()`, delivers over IPC to an already-running service, and then
//!   returns `None`, i.e. the process exits — and at this version it is
//!   additionally refused outright when settings or permanent-password changes
//!   are disabled (`:415`, `:419`). The connect-path `--password` / `--relay`
//!   at `src/core_main.rs:750`/`:755` are sub-flags of
//!   `core_main_invoke_new_connection` — the *connect* path, where this
//!   machine dials out to a peer — which is not what a host does.
//! - There are **no runtime environment variables** in RustDesk's config
//!   layer. `libs/hbb_common/src/config.rs` reads none at all — its only
//!   `std::env` uses are `current_dir`/`temp_dir` (`:654`, `:657`, `:754`) —
//!   and at this version the name `RENDEZVOUS_SERVER` does not occur anywhere
//!   in the Rust source. Its sole occurrence in the whole tree is
//!   `.github/workflows/playground.yml:27`, a CI secret for a custom build.
//!   The `option_env!("RENDEZVOUS_SERVER")` that older RustDesk carried is
//!   gone: the tree contains exactly one `option_env!` and it reads `TEST_TCP`
//!   (`src/rendezvous_mediator.rs:403`), while `using_public_server`
//!   (`src/common.rs:1735`-`:1737`) now consults only the config option. So the
//!   variable is not merely a compile-time constant — it is nothing at all.
//!   `RELAY_SERVER` likewise occurs nowhere as an environment-variable or
//!   identifier name; what *does* exist is `OPTION_RELAY_SERVER`
//!   (`config.rs:2665`), the Rust const naming the `"relay-server"` **config
//!   option**. Both environment variables were therefore inert.
//!
//! What a host does read is its TOML config, so this provider **seeds that
//! config** and then runs the host with a bare `--server`:
//!
//! - `XDG_CONFIG_HOME` → the per-session state dir. `Config::path`
//!   (`hbb_common/src/config.rs:662`-`:685`) resolves through
//!   `directories_next::ProjectDirs::from("", org, &APP_NAME)` — `APP_NAME`
//!   being `"RustDesk"` (`config.rs:61`) — whose Linux `config_dir` is
//!   `$XDG_CONFIG_HOME/<lowercased app name>`
//!   (`directories-next-2.0.0/src/lin.rs:61`, `:80`-`:84`) — hence
//!   `<state_dir>/rustdesk`, which is what [`rustdesk_config_dir`] returns.
//!   The variable must be absolute to be honoured (`lin.rs:61`), and it is. The
//!   two file names come from `Config::file_` (`config.rs:621`) plus
//!   `with_extension` (`config.rs:1407`).
//! - `RustDesk2.toml` ← [`rustdesk_server_config`]. The rendezvous endpoint is
//!   the `custom-rendezvous-server` option (`config.rs:2646`), read by
//!   `Config::get_rendezvous_server` (`config.rs:768`, `:771`) out of
//!   `Config2.options` (`config.rs:226`, reached through `Config::get_option`
//!   at `config.rs:1100`), which is this file (`Config2::file`,
//!   `config.rs:479`). `relay-server` is deliberately **left unset**:
//!   `get_relay_server` (`src/rendezvous_mediator.rs:742`-`:750`) falls back to
//!   what the rendezvous server hands out and then to `increase_port(host, +1)`
//!   — and `RENDEZVOUS_PORT` is 21116 against `RELAY_PORT` 21117
//!   (`config.rs:112`-`:113`), so `+1` is exactly the colocated hbbr. Writing
//!   the hbbs endpoint there — as the old `RELAY_SERVER` did — would aim the
//!   relay at the signalling port.
//! - `RustDesk.toml` ← [`rustdesk_identity_config`], seeded only when absent.
//!   `Config::get_permanent_password` (`config.rs:1166`) reads the `password`
//!   field of this file; `Config::load` (`config.rs:564`, `:567`) passes it
//!   through `decrypt_str_or_original`, which returns a non-ciphertext string
//!   verbatim (`hbb_common/src/password_security.rs:136`-`:155`) and re-stores
//!   it encrypted (`config.rs:608`-`:612`). So a plaintext seed is accepted
//!   once and self-encrypts. It is *not* rewritten on a later `start`, because
//!   the same file is where RustDesk keeps **both** the id it generated
//!   (`config.rs:590`-`:601`) and the signing key pair that identifies it
//!   (the `Config` struct's `key_pair` field, `config.rs:190`, generated and
//!   stored by `Config::get_key_pair` at `config.rs:974`-`:995`). Clobbering it
//!   would not merely change the id a viewer is dialling — it would rotate the
//!   host's key pair as well.
//!
//! # Config-field interpretation for this provider
//!
//! - `server_endpoint` — the self-hosted hbbs rendezvous endpoint, written as
//!   `custom-rendezvous-server`.
//! - `access_token` — the host's permanent access password, seeded into
//!   `RustDesk.toml`. It also pins `verification-method =
//!   "use-permanent-password"` (`password_security.rs:42`-`:51`), because the
//!   default `UseBothPasswords` additionally mints a six-character one-time
//!   password that grants the same control of an unattended host. The option is
//!   only set when a token exists: with no valid password at all,
//!   `approve-mode`'s default `Both` demands a human click
//!   (`src/server/connection.rs:2300`-`:2303`,
//!   `password_security.rs:72`), and nothing could connect.
//! - `host_id` — per-session identity. It names the state directory, so each
//!   session gets its own RustDesk config root rather than sharing
//!   `~/.config/rustdesk`. It is **not** the RustDesk id a viewer dials; see
//!   below.
//! - `web_client_url` — recorded for the viewer handle; this provider does not
//!   serve the web client itself (the self-hosted RustDesk web client does).
//!
//! # Verification status
//!
//! The process management here — spawn, PID capture, startup-liveness gate,
//! terminate/reap, cross-process PID reporting — is unit-tested against an
//! injected launcher ([`RustdeskProvider::with_executable`]) pointed at a
//! controllable fake host. The command shape and the seeded config are pure
//! functions ([`rustdesk_args`], [`rustdesk_env`], [`rustdesk_server_config`],
//! [`rustdesk_identity_config`]) tested on every platform, including the Darwin
//! hosts where no RustDesk binary can exist: `pkgs.rustdesk` declares
//! `meta.badPlatforms` for both Darwin arches, so
//! `nix/package-sets/computer-use.nix` confines it to `lib.optionals isLinux`.
//!
//! Two limitations are **settled from upstream source** — they needed a live
//! host no more than the argv spelling above did, and are stated here as
//! findings rather than as things still to measure:
//!
//! 1. *Per-session isolation of remote-view hosts does not hold for two
//!    concurrent **real** hosts on one Linux box: the second session's host dies
//!    at startup.* The IPC socket path is `/tmp/<APP_NAME>/ipc`
//!    (`config.rs:724`, `:743`, `:746`) with `APP_NAME` fixed at `"RustDesk"`
//!    (`config.rs:61`) — it is **not** per-session, and no environment variable
//!    moves it. `new_listener` (`src/ipc.rs:429`) calls `check_pid` (`:432`),
//!    which on finding a live peer returns early and deliberately leaves that
//!    peer's socket in place (`src/ipc.rs:993`, `:1007`-`:1009`; it unlinks the
//!    path only at `:1018`, once the peer is gone). The bind then fails, and
//!    `start_server` turns that error into `std::process::exit(-1)`
//!    (`src/server.rs:592`-`:598`). `XDG_CONFIG_HOME` isolates the *config*,
//!    which is what [`rustdesk_state_dir`] buys and all it buys.
//!
//!    Everything this provider and its caller do per session — the state
//!    directory, the registry entry, the PID set, a `stop` that signals only its
//!    own session's host — is correct and unit-tested, but tested against an
//!    injected fake host, which has no such process-wide singleton. So the
//!    session-scoped layer is sound and the ceiling sits *under* it, in
//!    upstream: today one Linux box supports one live RustDesk host at a time,
//!    whichever session owns it. Lifting that needs an upstream change (a
//!    configurable IPC path) or one host multiplexed across sessions — not a
//!    different wording here.
//! 2. *A root `rustdesk --service` on the same box overwrites the seeded
//!    config.* `sync_and_watch_config_dir` (`src/server.rs:724`, applying at
//!    `:745`-`:755`) pulls `Config`/`Config2` from the root service over the
//!    `_service` IPC and applies them.
//!
//! One thing remains **unsettled without a live RustDesk plus a live hbbs**, and
//! is recorded rather than guessed: *the provider never learns the RustDesk id a
//! viewer must dial.* `--get-id` (`src/core_main.rs:453`-`:455`) answers it, but
//! through `crate::ipc::get_id()`, i.e. by asking a host that is already running
//! — so it is a probe against a live host, not something derivable here.
//! `Config::load` (`config.rs:583`-`:589`) does accept a plaintext `id = "…"`
//! seed when `enc_id` is empty, which would let `host_id` *become* the RustDesk
//! id, but whether hbbs accepts a non-numeric id is not answerable from the
//! client source.
//!
//! Two routes that look like alternatives were checked and rejected, so they do
//! not get re-litigated: `--import-config <path>` (`src/core_main.rs:400`,
//! `import_config` at `:706`) only stores when the source file is *older* than
//! the executable (`:717`-`:718`), and a Nix-built `rustdesk` has an epoch
//! mtime, so a freshly written seed is always skipped; and
//! `HARD_SETTINGS["password"]` (`config.rs:1169`) is fed only by a `custom.txt`
//! blob (`src/common.rs:1785`-`:1797`) whose signature must verify against a
//! public key hardcoded in the binary (`src/common.rs:1883`-`:1893`, key at
//! `:1888`) before any of it reaches `HARD_SETTINGS` (`:1946`-`:1953`).

use ah_domain_types::remote_view::*;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Environment variable naming the RustDesk host executable. Lets a deployment
/// (and the unit tests) point the provider at a specific binary instead of
/// relying on `PATH`.
pub(crate) const RUSTDESK_BIN_ENV: &str = "AH_RUSTDESK_BIN";

/// Default executable name, resolved through `PATH`.
const DEFAULT_RUSTDESK_BIN: &str = "rustdesk";

/// How long `start` waits for the freshly spawned host to prove it did not die
/// on startup. A host that exits inside this window is reported as a failure.
///
/// This is a *window length*, not a sleep: [`RustdeskProvider::settle`] polls
/// and returns the moment the child is reaped, so a host that dies at 30 ms
/// costs 30 ms. No window length is *correct* — a host can always die at
/// window+1 ms — which is why a test that needs the "it died" branch to be
/// taken reliably overrides it through
/// [`RustdeskProvider::with_startup_settle`] rather than relying on this
/// production figure being generous enough.
const STARTUP_SETTLE: Duration = Duration::from_millis(400);

/// Poll granularity for the settle window and for termination waits.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long `stop` waits for a SIGTERM'd host to exit before escalating to
/// SIGKILL.
const TERMINATE_GRACE: Duration = Duration::from_millis(2000);

/// Detach a child into its own session so it survives this CLI process exit.
/// The remote-view host must keep running after the `ah desktop session
/// remote-view start` invocation that spawned it returns; a later `stop`
/// invocation terminates it by the PID persisted in the surface registry.
#[cfg(unix)]
fn detach(cmd: &mut Command) {
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid() is async-signal-safe and the only call made in the
    // forked child before exec.
    unsafe {
        cmd.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

#[cfg(not(unix))]
fn detach(_cmd: &mut Command) {}

/// Sanitize an arbitrary identifier into a single safe path segment.
fn sanitize_segment(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// Per-session RustDesk state directory (pure; testable).
///
/// RustDesk stores its id, permanent password and relay settings under
/// `$XDG_CONFIG_HOME/rustdesk`. Concurrent sessions must not share that
/// directory, so each session gets its own, derived from `host_id`.
///
/// This isolates the *config* and nothing else. RustDesk's IPC socket path is
/// process-wide (`/tmp/RustDesk/ipc`), so two concurrent real hosts on one box
/// still cannot both survive — see the module docs, settled limitation 1.
pub(crate) fn rustdesk_state_dir(base: &Path, host_id: &str) -> PathBuf {
    base.join(format!("ah-rustdesk-{}", sanitize_segment(host_id)))
}

/// Build the RustDesk host argument vector (pure; testable).
///
/// Exactly `--server`, and nothing else. RustDesk matches `--server` as
/// `args[0]` and consumes no operand (upstream `src/core_main.rs:374`-`:399` at
/// tag `1.4.6`), so every credential and endpoint has to reach the host through
/// its config instead — see the module docs and [`rustdesk_server_config`].
///
/// The (unused) config parameter is kept so the caller's whole command shape
/// still comes from one place, and so a future argv-carried option has an
/// obvious home.
pub(crate) fn rustdesk_args(_config: &RemoteViewConfig) -> Vec<String> {
    vec!["--server".to_string()]
}

/// Build the RustDesk host environment (pure; testable).
///
/// Only `XDG_CONFIG_HOME`, pointing at the per-session state directory.
/// RustDesk resolves its config root from it through `directories_next`
/// (upstream `hbb_common/src/config.rs:662`, `directories-next-2.0.0/src/lin.rs:61`),
/// and reads **no other environment variable** anywhere in its config layer.
pub(crate) fn rustdesk_env(state_dir: &Path) -> Vec<(String, String)> {
    vec![(
        "XDG_CONFIG_HOME".to_string(),
        state_dir.to_string_lossy().into_owned(),
    )]
}

/// Name of RustDesk's mutable-options file, holding `custom-rendezvous-server`.
const RUSTDESK_SERVER_CONFIG_FILE: &str = "RustDesk2.toml";

/// Name of RustDesk's identity file, holding the permanent password (and, once
/// the host has run, the id and key pair it generated for itself).
const RUSTDESK_IDENTITY_CONFIG_FILE: &str = "RustDesk.toml";

/// The directory RustDesk derives from `XDG_CONFIG_HOME` (pure; testable).
///
/// `directories_next::ProjectDirs::from("", org, "RustDesk").config_dir()` is
/// `$XDG_CONFIG_HOME` joined with the lowercased, space-stripped application
/// name (`directories-next-2.0.0/src/lin.rs:61`, `:84`).
pub(crate) fn rustdesk_config_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("rustdesk")
}

/// Render `value` as a TOML basic string, escaping what TOML requires.
fn toml_basic_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Contents of `RustDesk2.toml` for this session (pure; testable).
///
/// Names the self-hosted rendezvous server, and — only when a token exists —
/// pins the permanent password as the sole accepted credential. `relay-server`
/// is left unset on purpose: upstream falls back to the relay the rendezvous
/// server advertises, then to the rendezvous host at port+1
/// (`src/rendezvous_mediator.rs:742`-`:750`) — and `RENDEZVOUS_PORT` 21116
/// against `RELAY_PORT` 21117 (`hbb_common/src/config.rs:112`-`:113`) makes
/// that +1 exactly the colocated hbbr.
pub(crate) fn rustdesk_server_config(config: &RemoteViewConfig) -> String {
    let mut out = String::from("[options]\n");
    out.push_str(&format!(
        "custom-rendezvous-server = {}\n",
        toml_basic_string(&config.server_endpoint)
    ));
    if config.access_token.is_some() {
        out.push_str("verification-method = \"use-permanent-password\"\n");
    }
    out
}

/// Contents of `RustDesk.toml` for this session, or `None` when the config
/// supplies no token (pure; testable).
///
/// A plaintext password is accepted verbatim on load and re-stored encrypted
/// (`hbb_common/src/password_security.rs:136`-`:155`, `config.rs:564`/`:608`).
pub(crate) fn rustdesk_identity_config(config: &RemoteViewConfig) -> Option<String> {
    config
        .access_token
        .as_ref()
        .map(|token| format!("password = {}\n", toml_basic_string(token)))
}

/// Create `path` for writing, failing if it already exists, and — on unix —
/// with `0600` from the moment it appears, so a password never has a window at
/// a wider mode.
fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

/// Materialise the config a `rustdesk --server` host will read.
///
/// `RustDesk2.toml` is rewritten every start: those keys are ours, and RustDesk
/// only ever adds to the map around them. `RustDesk.toml` is seeded **only when
/// absent**, because after the first run it also carries the id the host
/// generated for itself (`hbb_common/src/config.rs:590`-`:601`) *and* its
/// signing key pair (`config.rs:190`, written by `get_key_pair` at
/// `config.rs:974`-`:995`); rewriting it would change the identity a viewer is
/// dialling and rotate the key pair behind it.
fn seed_rustdesk_config(state_dir: &Path, config: &RemoteViewConfig) -> Result<(), String> {
    use std::io::Write;

    let dir = rustdesk_config_dir(state_dir);
    std::fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "failed to create RustDesk config dir {}: {e}",
            dir.display()
        )
    })?;

    let server_path = dir.join(RUSTDESK_SERVER_CONFIG_FILE);
    std::fs::write(&server_path, rustdesk_server_config(config)).map_err(|e| {
        format!(
            "failed to write the RustDesk server config {}: {e}",
            server_path.display()
        )
    })?;

    if let Some(identity) = rustdesk_identity_config(config) {
        let identity_path = dir.join(RUSTDESK_IDENTITY_CONFIG_FILE);
        match create_private(&identity_path) {
            Ok(mut file) => file.write_all(identity.as_bytes()).map_err(|e| {
                format!(
                    "failed to write the RustDesk identity config {}: {e}",
                    identity_path.display()
                )
            })?,
            // Already seeded by an earlier start of this same session: leave
            // the host's generated id and key pair alone.
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(format!(
                    "failed to create the RustDesk identity config {}: {e}",
                    identity_path.display()
                ));
            }
        }
    }

    Ok(())
}

/// Whether `pid` still refers to a live (or not-yet-reaped) process.
///
/// Sentinel PIDs (`<= 1`) are never considered live, so a placeholder can
/// never masquerade as a running host.
#[cfg(unix)]
pub(crate) fn pid_alive(pid: u32) -> bool {
    if pid <= 1 {
        return false;
    }
    // SAFETY: signal 0 performs error checking only; it delivers no signal.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

#[cfg(not(unix))]
pub(crate) fn pid_alive(_pid: u32) -> bool {
    false
}

/// RustDesk remote-view provider managing a real host child process.
pub struct RustdeskProvider {
    executable: PathBuf,
    /// Base directory under which each session's RustDesk state dir is made.
    state_base: PathBuf,
    config: Option<RemoteViewConfig>,
    /// How long `start` gives a freshly spawned host to prove it survived
    /// startup. [`STARTUP_SETTLE`] in production; overridable for tests that
    /// must observe the "the host died" branch deterministically.
    startup_settle: Duration,
    state: RemoteViewConnectionState,
    child: Option<Child>,
    host_pid: Option<u32>,
    state_dir: Option<PathBuf>,
}

impl RustdeskProvider {
    /// Construct a provider that launches the deployment's RustDesk binary
    /// (`$AH_RUSTDESK_BIN`, else `rustdesk` from `PATH`).
    pub fn new() -> Self {
        let executable = std::env::var_os(RUSTDESK_BIN_ENV)
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(DEFAULT_RUSTDESK_BIN));
        Self {
            executable,
            state_base: std::env::temp_dir(),
            config: None,
            startup_settle: STARTUP_SETTLE,
            state: RemoteViewConnectionState::Disconnected,
            child: None,
            host_pid: None,
            state_dir: None,
        }
    }

    /// Point the provider at a specific host executable.
    ///
    /// This is the injection seam that makes the launch/track/stop/reap logic
    /// testable without a real RustDesk — which matters because RustDesk is not
    /// buildable on Darwin at all (nixpkgs `meta.badPlatforms`), so the process
    /// management would otherwise be unverifiable on a macOS developer host.
    pub fn with_executable(mut self, executable: impl Into<PathBuf>) -> Self {
        self.executable = executable.into();
        self
    }

    /// Place per-session RustDesk state directories under `base` instead of the
    /// system temp dir, so concurrent tests (and concurrent hosts) do not share
    /// one.
    pub fn with_state_base(mut self, base: impl Into<PathBuf>) -> Self {
        self.state_base = base.into();
        self
    }

    /// Set the startup settle window, overriding [`STARTUP_SETTLE`].
    ///
    /// This exists for the same reason as [`Self::with_executable`]: to keep a
    /// test's assertion about *this provider's behaviour* from smuggling in a
    /// second, unrelated assertion about how fast the host machine is.
    ///
    /// `start`'s "did the host survive startup?" question is answered by a
    /// window, and no window length is correct — a host can always die one
    /// millisecond after it closes. 400 ms is a reasonable production
    /// heuristic, but a test whose subject is *"a host that exits during
    /// startup is reported as a failure"* must not also be asserting *"400 ms
    /// is always enough for `/bin/sh` to start and exit on a loaded machine"*,
    /// which is false: under fork/exec contention that has been measured close
    /// to a second. Such a test passes a window long enough that the second
    /// assertion cannot fail, which costs it nothing — [`Self::settle`]
    /// returns the instant the child is reaped, so a longer window only
    /// lengthens the *worst* case, never the observed one.
    ///
    /// Raising [`STARTUP_SETTLE`] instead would be the wrong trade: `settle`
    /// burns the whole window on the *successful* path, so every real `start`
    /// would pay for one test's timing margin — and it would only make the
    /// race rarer, never remove it.
    pub fn with_startup_settle(mut self, window: Duration) -> Self {
        self.startup_settle = window;
        self
    }

    /// Wait out the startup settle window, failing if the child exits inside
    /// it. Returns the child's exit description when it died.
    fn settle(child: &mut Child, window: Duration) -> Option<String> {
        let deadline = Instant::now() + window;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(status)) => return Some(format!("{status}")),
                Ok(None) => std::thread::sleep(POLL_INTERVAL),
                Err(err) => return Some(format!("could not poll host process: {err}")),
            }
        }
        // One last check right at the boundary.
        match child.try_wait() {
            Ok(Some(status)) => Some(format!("{status}")),
            _ => None,
        }
    }

    /// Terminate and reap the child. Reaping matters: an unreaped child stays a
    /// zombie and every PID-based liveness probe keeps reporting it alive.
    fn terminate_child(child: &mut Child) {
        #[cfg(unix)]
        {
            let pid = child.id();
            if pid > 1 {
                // SAFETY: SIGTERM to a PID this process owns as a child.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
            let deadline = Instant::now() + TERMINATE_GRACE;
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => return,
                    Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
                    _ => break,
                }
            }
        }
        let _ = child.kill();
        let _ = child.wait();
    }
}

impl Default for RustdeskProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl RemoteViewOperations for RustdeskProvider {
    fn start(&mut self, config: &RemoteViewConfig) -> Result<RemoteViewStatus, String> {
        if self.state == RemoteViewConnectionState::Connected {
            return Err("provider is already started".to_string());
        }

        let state_dir = rustdesk_state_dir(&self.state_base, &config.host_id);
        std::fs::create_dir_all(&state_dir).map_err(|e| {
            format!(
                "failed to create RustDesk state dir {}: {e}",
                state_dir.display()
            )
        })?;

        // The endpoint and the password reach the host through its config, not
        // through argv or the environment — see the module docs. Seeding has to
        // happen before the spawn, because the host reads this on startup.
        seed_rustdesk_config(&state_dir, config)?;

        self.state = RemoteViewConnectionState::Connecting;

        let mut cmd = Command::new(&self.executable);
        cmd.args(rustdesk_args(config))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in rustdesk_env(&state_dir) {
            cmd.env(key, value);
        }
        detach(&mut cmd);

        let mut child = cmd.spawn().map_err(|e| {
            self.state = RemoteViewConnectionState::Disconnected;
            format!(
                "failed to launch the RustDesk host at {} (is RustDesk installed? \
                 it is unavailable on macOS — see nix/package-sets/computer-use.nix): {e}",
                self.executable.display()
            )
        })?;

        if let Some(exit) = Self::settle(&mut child, self.startup_settle) {
            let _ = child.wait();
            self.state = RemoteViewConnectionState::Disconnected;
            self.host_pid = None;
            return Err(format!(
                "the RustDesk host at {} exited during startup ({exit}); \
                 no remote-view host is running",
                self.executable.display()
            ));
        }

        self.host_pid = Some(child.id());
        self.child = Some(child);
        self.state_dir = Some(state_dir);
        self.config = Some(config.clone());
        self.state = RemoteViewConnectionState::Connected;

        Ok(self.status())
    }

    fn stop(&mut self) -> Result<(), String> {
        if self.state == RemoteViewConnectionState::Disconnected {
            return Err("provider is not running".to_string());
        }

        if let Some(mut child) = self.child.take() {
            Self::terminate_child(&mut child);
        }

        self.state = RemoteViewConnectionState::Disconnected;
        self.host_pid = None;
        self.config = None;
        self.state_dir = None;

        Ok(())
    }

    fn status(&self) -> RemoteViewStatus {
        RemoteViewStatus {
            provider: RemoteViewProvider::Rustdesk,
            state: self.state.clone(),
            // RustDesk does not expose a viewer count through the host process
            // interface; reporting a fabricated number here would be worse than
            // reporting none.
            viewer_count: 0,
            host_pid: self.host_pid,
        }
    }

    /// The PIDs of the host children this provider spawned and has not yet
    /// reaped through [`RemoteViewOperations::stop`].
    ///
    /// This is a *record of what was spawned*, not a liveness probe: a child
    /// that has since exited on its own is still listed. Filtering here would
    /// mean either `kill(pid, 0)`, which reports an unreaped child as alive and
    /// so filters nothing, or `try_wait`, which reaps — and reaping behind the
    /// caller's back inside a `&self` accessor is worse than reporting one PID
    /// too many.
    ///
    /// That is sufficient at the one call site.
    /// `session_remote_view::start_surface` calls this immediately after
    /// `start` returned `Ok`, and `start` only returns `Ok` after the child has
    /// survived the [`STARTUP_SETTLE`] window — so a non-empty result there
    /// describes a host that was alive microseconds earlier. What the caller
    /// needs is *which PIDs to persist for a later `stop`*, which is exactly
    /// this; liveness of a persisted PID is answered later, and by probe, in
    /// `SessionSurfaceEntry::is_live`.
    ///
    /// Only a genuinely spawned child is reported. A provider that never
    /// launched anything reports nothing, which is what lets the surface
    /// registry distinguish a real host from a state-tracking placeholder.
    fn pids(&self) -> Vec<u32> {
        self.child.iter().map(|child| child.id()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(host_id: &str, token: Option<&str>) -> RemoteViewConfig {
        RemoteViewConfig {
            provider: RemoteViewProvider::Rustdesk,
            server_endpoint: "relay.example.com:21116".to_string(),
            host_id: host_id.to_string(),
            access_token: token.map(str::to_string),
            web_client_url: None,
        }
    }

    // ---------------------------------------------------------------
    // Pure command-shape halves — run on every platform, including the
    // Darwin hosts where no RustDesk binary can exist.
    // ---------------------------------------------------------------

    /// `--server` is matched as `args[0]` and consumes no operand (upstream
    /// `src/core_main.rs:374`-`:399` at tag `1.4.6`), so the argv is that word
    /// and nothing else — with or without a token. Anything appended would be
    /// read by no one.
    #[test]
    fn rustdesk_args_are_the_bare_host_flag_whatever_the_config_carries() {
        assert_eq!(
            rustdesk_args(&cfg("s1", None)),
            vec!["--server".to_string()]
        );
        assert_eq!(
            rustdesk_args(&cfg("s1", Some("hunter2"))),
            vec!["--server".to_string()]
        );
    }

    /// The token must not reach argv. `--password` as `args[0]` is the
    /// set-password-and-exit command (`src/core_main.rs:414`-`:434`), which
    /// needs `is_installed() && is_root()` and then terminates the process; the
    /// connect-path `--password`/`--relay` (`:750`/`:755`) belong to the
    /// *connect* path. Either way a host never sees the secret this way — and
    /// it would be on the process table for every local user.
    #[test]
    fn the_access_token_never_appears_on_the_command_line() {
        let args = rustdesk_args(&cfg("s1", Some("hunter2")));
        assert!(
            !args.iter().any(|a| a == "hunter2" || a == "--password"),
            "token or --password leaked into argv: {args:?}"
        );
    }

    /// RustDesk's config layer reads exactly one environment variable that
    /// matters here. At tag `1.4.6` the name `RENDEZVOUS_SERVER` does not occur
    /// in the Rust source at all (its sole tree occurrence is
    /// `.github/workflows/playground.yml:27`), and `RELAY_SERVER` occurs
    /// nowhere as a variable or identifier — only `OPTION_RELAY_SERVER`
    /// (`hbb_common/src/config.rs:2665`), which names a *config option*, not an
    /// env var. So neither may be emitted as if it configured anything.
    #[test]
    fn rustdesk_env_is_only_the_per_session_config_root() {
        let state = PathBuf::from("/run/ah/ah-rustdesk-s1");
        let env = rustdesk_env(&state);
        assert_eq!(
            env,
            vec![(
                "XDG_CONFIG_HOME".to_string(),
                "/run/ah/ah-rustdesk-s1".to_string()
            )]
        );
    }

    /// `$XDG_CONFIG_HOME/rustdesk` — `directories_next` lowercases the app name
    /// and joins it onto the variable (`directories-next-2.0.0/src/lin.rs:61`,
    /// `:80`), so seeding anywhere else writes files the host never opens.
    #[test]
    fn the_seeded_config_lands_where_rustdesk_looks_for_it() {
        assert_eq!(
            rustdesk_config_dir(Path::new("/run/ah/ah-rustdesk-s1")),
            PathBuf::from("/run/ah/ah-rustdesk-s1/rustdesk")
        );
    }

    /// The rendezvous endpoint is the `custom-rendezvous-server` option
    /// (`hbb_common/src/config.rs:768`, `:2646`), and `relay-server` is left
    /// unset so `get_relay_server` (`src/rendezvous_mediator.rs:742`-`:750`)
    /// uses what hbbs advertises, else the hbbs host at port+1 — the colocated
    /// hbbr (`RENDEZVOUS_PORT` 21116 vs `RELAY_PORT` 21117, `config.rs:112`).
    /// Writing the hbbs endpoint there would aim the relay at the signalling
    /// port.
    #[test]
    fn the_server_config_names_the_rendezvous_server_and_leaves_the_relay_to_it() {
        let rendered = rustdesk_server_config(&cfg("s1", None));
        assert!(
            rendered.contains("custom-rendezvous-server = \"relay.example.com:21116\""),
            "rendered: {rendered}"
        );
        assert!(
            !rendered.contains("relay-server"),
            "relay-server must stay unset: {rendered}"
        );
    }

    /// With a token, the permanent password becomes the *only* credential.
    /// Upstream's default is `UseBothPasswords`
    /// (`hbb_common/src/password_security.rs:42`-`:51`, defaulted at `:49`),
    /// which also mints a six-character one-time password that grants the same
    /// control of an unattended host.
    #[test]
    fn a_token_pins_the_permanent_password_as_the_only_credential() {
        let rendered = rustdesk_server_config(&cfg("s1", Some("hunter2")));
        assert!(
            rendered.contains("verification-method = \"use-permanent-password\""),
            "rendered: {rendered}"
        );
    }

    /// Without a token there is no permanent password, and pinning that method
    /// would leave `has_valid_password()` false — which makes `approve-mode`'s
    /// default `Both` demand a human click (`src/server/connection.rs:2303`,
    /// `password_security.rs:72`) and nothing could connect at all.
    #[test]
    fn no_token_leaves_the_verification_method_alone() {
        let rendered = rustdesk_server_config(&cfg("s1", None));
        assert!(
            !rendered.contains("verification-method"),
            "rendered: {rendered}"
        );
    }

    /// `Config::get_permanent_password` reads the `password` field of
    /// `RustDesk.toml` (`hbb_common/src/config.rs:1166`); a plaintext seed is
    /// returned verbatim by `decrypt_str_or_original`
    /// (`password_security.rs:136`-`:155`) and re-stored encrypted.
    #[test]
    fn the_identity_config_seeds_the_permanent_password_only_when_there_is_one() {
        assert_eq!(
            rustdesk_identity_config(&cfg("s1", Some("hunter2"))).as_deref(),
            Some("password = \"hunter2\"\n")
        );
        assert_eq!(rustdesk_identity_config(&cfg("s1", None)), None);
    }

    /// A token containing a quote or a backslash must not be able to break out
    /// of its TOML string and forge further keys.
    #[test]
    fn seeded_values_are_escaped_as_toml_basic_strings() {
        let mut config = cfg("s1", Some("he said \"hi\"\\ and\nmore"));
        config.server_endpoint = "host\"\\x:21116".to_string();
        assert_eq!(
            rustdesk_identity_config(&config).as_deref(),
            Some("password = \"he said \\\"hi\\\"\\\\ and\\nmore\"\n")
        );
        assert!(
            rustdesk_server_config(&config)
                .contains("custom-rendezvous-server = \"host\\\"\\\\x:21116\""),
            "rendered: {}",
            rustdesk_server_config(&config)
        );
    }

    /// The seeder writes both files under the directory the host reads, and the
    /// password file is not world-readable.
    #[test]
    fn seeding_writes_both_files_where_the_host_reads_them() {
        let base = tempfile::tempdir().expect("tempdir");
        let state = rustdesk_state_dir(base.path(), "s1");
        std::fs::create_dir_all(&state).expect("state dir");
        seed_rustdesk_config(&state, &cfg("s1", Some("hunter2"))).expect("seed");

        let dir = rustdesk_config_dir(&state);
        let server = std::fs::read_to_string(dir.join("RustDesk2.toml")).expect("RustDesk2.toml");
        assert!(
            server.contains("custom-rendezvous-server = \"relay.example.com:21116\""),
            "server config: {server}"
        );
        let identity = std::fs::read_to_string(dir.join("RustDesk.toml")).expect("RustDesk.toml");
        assert_eq!(identity, "password = \"hunter2\"\n");

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("RustDesk.toml"))
                .expect("identity metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600, "identity config is readable by others");
        }
    }

    /// A restart of the same session must not wipe the id and key pair the host
    /// generated into `RustDesk.toml` (`hbb_common/src/config.rs:590`-`:601`
    /// for the id, `:190` and `:974`-`:995` for the key pair) — that is the
    /// identity a viewer is dialling, and the key pair that authenticates it.
    /// The server options, which are ours alone, are refreshed.
    #[test]
    fn re_seeding_refreshes_the_server_options_but_never_the_identity() {
        let base = tempfile::tempdir().expect("tempdir");
        let state = rustdesk_state_dir(base.path(), "s1");
        std::fs::create_dir_all(&state).expect("state dir");
        seed_rustdesk_config(&state, &cfg("s1", Some("hunter2"))).expect("first seed");

        let dir = rustdesk_config_dir(&state);
        // Stand in for what the host writes back on its first run.
        let host_written = "id = \"123456789\"\npassword = \"00deadbeef\"\n";
        std::fs::write(dir.join("RustDesk.toml"), host_written).expect("host rewrite");

        let mut second = cfg("s1", Some("hunter2"));
        second.server_endpoint = "other.example.com:21116".to_string();
        seed_rustdesk_config(&state, &second).expect("second seed");

        assert_eq!(
            std::fs::read_to_string(dir.join("RustDesk.toml")).expect("RustDesk.toml"),
            host_written,
            "the host's own identity was clobbered"
        );
        assert!(
            std::fs::read_to_string(dir.join("RustDesk2.toml"))
                .expect("RustDesk2.toml")
                .contains("custom-rendezvous-server = \"other.example.com:21116\""),
            "the server options were not refreshed"
        );
    }

    /// With no token there is no password to seed, so no identity file is
    /// created at all — an empty one would look like a host that had run.
    #[test]
    fn seeding_without_a_token_writes_no_identity_file() {
        let base = tempfile::tempdir().expect("tempdir");
        let state = rustdesk_state_dir(base.path(), "s1");
        std::fs::create_dir_all(&state).expect("state dir");
        seed_rustdesk_config(&state, &cfg("s1", None)).expect("seed");
        assert!(!rustdesk_config_dir(&state).join("RustDesk.toml").exists());
    }

    /// Two sessions must never share RustDesk's id/password state directory.
    /// This is *config* isolation only; RustDesk's process-wide IPC socket
    /// still caps one live host per box (module docs, settled limitation 1).
    #[test]
    fn rustdesk_state_dir_is_per_session_and_path_safe() {
        let base = PathBuf::from("/run/ah");
        assert_ne!(
            rustdesk_state_dir(&base, "session-a"),
            rustdesk_state_dir(&base, "session-b")
        );
        let escaped = rustdesk_state_dir(&base, "../../etc");
        assert_eq!(escaped, base.join("ah-rustdesk-______etc"));
        assert!(escaped.starts_with(&base));
    }

    #[test]
    fn a_fresh_provider_reports_no_host_and_no_pids() {
        let provider = RustdeskProvider::new();
        let status = provider.status();
        assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(status.host_pid, None);
        assert_eq!(status.provider, RemoteViewProvider::Rustdesk);
        assert!(provider.pids().is_empty());
    }

    #[test]
    fn stop_when_not_running_returns_an_error() {
        let mut provider = RustdeskProvider::new();
        assert!(provider.stop().is_err());
    }

    // ---------------------------------------------------------------
    // Process-management halves, exercised against a controllable fake
    // host. These are the anti-stub checks: they cannot be satisfied by
    // a provider that only tracks state.
    // ---------------------------------------------------------------

    #[cfg(unix)]
    mod process {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        /// A fake RustDesk host. `body` is the shell fragment that decides how
        /// it behaves (long-lived, or exiting immediately). It records its argv
        /// and environment to `marker` first, so a test can prove the binary was
        /// really executed with the intended command shape — something no
        /// placeholder PID can fake.
        fn fake_host(dir: &Path, name: &str, body: &str) -> PathBuf {
            let marker = dir.join(format!("{name}.argv"));
            let env_marker = dir.join(format!("{name}.env"));
            let path = dir.join(name);
            let script = format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$@\" > {marker}\n\
                 env > {env}\n\
                 {body}\n",
                marker = marker.display(),
                env = env_marker.display(),
                body = body,
            );
            std::fs::write(&path, script).expect("write fake host");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake host");
            path
        }

        /// A host that stays up far longer than any test needs, but not
        /// forever: if a test panics before `stop`, the leaked process reaps
        /// itself in about two minutes instead of spinning until reboot.
        fn long_lived(dir: &Path, name: &str) -> PathBuf {
            fake_host(
                dir,
                name,
                "i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done",
            )
        }

        fn marker_of(dir: &Path, name: &str, suffix: &str) -> String {
            let path = dir.join(format!("{name}.{suffix}"));
            for _ in 0..100 {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if !text.is_empty() {
                        return text;
                    }
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            panic!("fake host never wrote {}", path.display());
        }

        fn provider_for(dir: &Path, name: &str) -> RustdeskProvider {
            RustdeskProvider::new()
                .with_executable(long_lived(dir, name))
                .with_state_base(dir)
        }

        /// `start` must launch a real process: the PID it reports has to be a
        /// live, non-sentinel PID, and the executable has to have actually run.
        /// A provider that transitions to `Connected` with a placeholder PID
        /// fails both halves.
        #[test]
        fn start_launches_a_real_host_process() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "host");

            let status = provider.start(&cfg("session-real", None)).unwrap();

            assert_eq!(status.state, RemoteViewConnectionState::Connected);
            let pid = status.host_pid.expect("a started host must report a PID");
            assert!(pid > 1, "PID {pid} is a sentinel, not a real process");
            assert!(pid_alive(pid), "PID {pid} does not refer to a live process");
            // The binary really executed, with the command shape we built.
            assert_eq!(marker_of(dir.path(), "host", "argv").trim(), "--server");

            provider.stop().unwrap();
        }

        /// The per-session state dir must reach the host *process*, and the
        /// endpoint and password must be on disk underneath it *before* that
        /// process starts — not merely held in the provider's own struct. The
        /// inert `RENDEZVOUS_SERVER`/`RELAY_SERVER` spelling must not come back:
        /// upstream reads neither at runtime, and neither name even occurs in
        /// its Rust source at tag `1.4.6` — the tree's sole `option_env!` reads
        /// `TEST_TCP` (`src/rendezvous_mediator.rs:403`) — so emitting them
        /// would look like configuration and configure nothing.
        #[test]
        fn the_launched_host_receives_its_state_dir_with_the_config_already_seeded() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "envhost");

            provider.start(&cfg("session-env", Some("hunter2"))).unwrap();
            let env = marker_of(dir.path(), "envhost", "env");

            let expected = rustdesk_state_dir(dir.path(), "session-env");
            assert!(
                env.contains(&format!("XDG_CONFIG_HOME={}", expected.display())),
                "host env missing the per-session state dir {}:\n{env}",
                expected.display()
            );
            assert!(expected.is_dir(), "the state dir must be created on start");
            for inert in ["RENDEZVOUS_SERVER", "RELAY_SERVER"] {
                assert!(
                    !env.contains(inert),
                    "{inert} is not read by RustDesk at runtime and must not be set:\n{env}"
                );
            }

            // The fake host wrote its markers, so it was running by the time
            // this ran — which makes these files' existence a statement about
            // ordering, not just about the seeder.
            let config_dir = rustdesk_config_dir(&expected);
            assert!(
                std::fs::read_to_string(config_dir.join("RustDesk2.toml"))
                    .expect("RustDesk2.toml must exist before the host starts")
                    .contains("custom-rendezvous-server = \"relay.example.com:21116\""),
                "the host's config does not name the rendezvous server"
            );
            assert_eq!(
                std::fs::read_to_string(config_dir.join("RustDesk.toml"))
                    .expect("RustDesk.toml must exist before the host starts"),
                "password = \"hunter2\"\n"
            );

            provider.stop().unwrap();
        }

        /// `pids()` is the hook the surface registry persists so a *different*
        /// `ah` process can stop a detached host. It must report the live child,
        /// never a sentinel.
        #[test]
        fn pids_report_the_live_child_and_never_a_sentinel() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "pidhost");

            provider.start(&cfg("session-pids", None)).unwrap();
            let pids = provider.pids();

            assert_eq!(
                pids.len(),
                1,
                "expected exactly the host child, got {pids:?}"
            );
            assert!(pids[0] > 1, "pids() returned sentinel {:?}", pids);
            assert_eq!(Some(pids[0]), provider.status().host_pid);
            assert!(pid_alive(pids[0]));

            provider.stop().unwrap();
            assert!(
                provider.pids().is_empty(),
                "a stopped provider must report no PIDs"
            );
        }

        /// `stop` must actually terminate *and reap* the host. Reaping is what
        /// makes the assertion non-vacuous: an unreaped child is a zombie, and a
        /// `kill(pid, 0)` probe reports a zombie as alive.
        #[test]
        fn stop_terminates_and_reaps_the_host_process() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "stophost");

            let pid = provider
                .start(&cfg("session-stop", None))
                .unwrap()
                .host_pid
                .expect("a started host must report a PID");
            assert!(pid_alive(pid));

            provider.stop().unwrap();

            assert!(
                !pid_alive(pid),
                "PID {pid} survived stop (or was left unreaped as a zombie)"
            );
            let status = provider.status();
            assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
            assert_eq!(status.host_pid, None);
        }

        /// The settle window this test hands the provider.
        ///
        /// It is not a tuned timeout and nothing here waits for it: the fake
        /// host's `exit 3` is unconditional, so `settle` returns the instant
        /// the child is reaped — tens of milliseconds, the same as with the
        /// 400 ms production default. The window is reached only if the host
        /// machine cannot run a three-line `/bin/sh` script in half a minute,
        /// at which point the whole suite is already lost. See
        /// [`RustdeskProvider::with_startup_settle`] for why the production
        /// default is deliberately not used here.
        const DYING_HOST_SETTLE: Duration = Duration::from_secs(30);

        /// A host that dies on startup must be reported as a failure. This is
        /// the difference between "the command succeeded" and "a viewer can
        /// connect"; the old stub could not tell them apart.
        ///
        /// The subject is the *branch*, not the window: what must hold is that
        /// a host observed to have exited is reported as an error and leaves no
        /// `Connected` state, PID or `pids()` entry behind. Whether 400 ms
        /// happens to be long enough for `/bin/sh` to write two files and exit
        /// on a contended machine is a property of the machine, not of this
        /// provider, and asserting it here made the test fail ~9% of the time
        /// under fork/exec churn. `DYING_HOST_SETTLE` takes that second,
        /// unintended assertion off the table; the 400 ms default stays covered
        /// by the long-lived-host tests above, which all start through it.
        #[test]
        fn start_fails_when_the_host_exits_during_startup() {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = fake_host(dir.path(), "dying", "exit 3");
            let mut provider = RustdeskProvider::new()
                .with_executable(path)
                .with_state_base(dir.path())
                .with_startup_settle(DYING_HOST_SETTLE);

            let err = provider
                .start(&cfg("session-dying", None))
                .expect_err("a host that exits at startup must not report Connected");

            assert!(
                err.contains("exited during startup"),
                "unhelpful error: {err}"
            );
            assert_eq!(
                provider.status().state,
                RemoteViewConnectionState::Disconnected
            );
            assert_eq!(provider.status().host_pid, None);
            assert!(provider.pids().is_empty());
        }

        /// A missing binary is an error, not a silent success. On macOS this is
        /// the real-world path: RustDesk cannot be installed at all.
        #[test]
        fn start_fails_when_the_host_binary_is_missing() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = RustdeskProvider::new()
                .with_executable(dir.path().join("definitely-not-installed"))
                .with_state_base(dir.path());

            let err = provider
                .start(&cfg("session-missing", None))
                .expect_err("a missing RustDesk binary must fail the start");

            assert!(err.contains("failed to launch"), "unhelpful error: {err}");
            assert_eq!(
                provider.status().state,
                RemoteViewConnectionState::Disconnected
            );
        }

        #[test]
        fn double_start_is_refused_and_leaves_the_first_host_running() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "dbl");

            let pid = provider.start(&cfg("session-dbl", None)).unwrap().host_pid.unwrap();
            assert!(provider.start(&cfg("session-dbl", None)).is_err());
            assert!(pid_alive(pid), "the refused second start killed the first");
            assert_eq!(provider.pids(), vec![pid]);

            provider.stop().unwrap();
        }

        #[test]
        fn start_stop_start_yields_a_different_live_host() {
            let dir = tempfile::tempdir().expect("tempdir");
            let mut provider = provider_for(dir.path(), "cycle");

            let first = provider.start(&cfg("session-cycle", None)).unwrap().host_pid.unwrap();
            provider.stop().unwrap();
            let second = provider.start(&cfg("session-cycle", None)).unwrap().host_pid.unwrap();

            assert_ne!(first, second, "restart reused a stale PID");
            assert!(pid_alive(second));
            assert!(!pid_alive(first));

            provider.stop().unwrap();
        }
    }
}
