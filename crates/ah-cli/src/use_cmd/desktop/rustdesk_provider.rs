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
//! - `RustDesk.toml` ← [`rustdesk_identity_config`], written only when there is
//!   a token. `Config::get_permanent_password` (`config.rs:1166`) reads the
//!   `password` field of this file; `Config::load` (`config.rs:564`, `:567`)
//!   passes it through `decrypt_str_or_original`, which returns a
//!   non-ciphertext string verbatim (`hbb_common/src/password_security.rs:136`-
//!   `:155`) and re-stores it encrypted (`config.rs:608`-`:612`). So a
//!   plaintext seed is accepted once and self-encrypts. The host also writes
//!   the id it generated (`config.rs:590`-`:601`) and its signing key pair
//!   (`config.rs:190`, `:974`-`:995`) into this file.
//!
//! Both files are written **fresh on every start**, into a state dir made
//! afresh under a private base ([`default_state_base`]; issue SEC-497). An
//! earlier design kept an existing `RustDesk.toml` to preserve that id and key
//! pair, with the state dir in the shared temp dir: a `RustDesk.toml` another
//! local user planted there set the host's permanent password and id, and
//! `RustDesk2.toml` was written through whatever link was in its place. The
//! cost of starting fresh is small: without a seeded id the host derives it
//! from the NIC MAC, so the id a viewer dials does not change; the key pair is
//! new on each start, and the permanent password is exactly this start's token
//! (or none).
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
//!   only set when a token exists, and what happens when it is *not* set was
//!   measured rather than reasoned (finding 9): a token-less host is **not**
//!   left with "no valid password at all", so `approve-mode`'s default `Both`
//!   does **not** fall through to the human-click branch
//!   (`src/server/connection.rs:2300`-`:2303`) — the one-time password keeps
//!   `has_valid_password()` true (`password_security.rs:72`-`:75`), and a viewer
//!   is answered `Wrong password` until a human reads that OTP off the host's
//!   own screen. Either way nothing connects unattended without the token; the
//!   point of pinning the option is to stop the OTP being a second, unmanaged
//!   credential to the same host.
//! - `host_id` — per-session identity. It names the state directory, so each
//!   session gets its own RustDesk config root rather than sharing
//!   `~/.config/rustdesk`. It is **not** the RustDesk id a viewer dials; see
//!   below.
//! - `web_client_url` — recorded for the viewer handle; this provider does not
//!   serve the web client itself (the self-hosted RustDesk web client does).
//!
//! # What a live host actually did
//!
//! Everything in this section was **measured**, on 2026-09-21, against a real
//! `rustdesk --server` started with exactly the argv, environment and seeded
//! files the functions above produce. It is not reasoning from source, and
//! where it contradicts what was previously reasoned from source, the
//! measurement is what is recorded — the two such contradictions are called
//! out below.
//!
//! The measurement host: a throwaway `tart` guest cloned from
//! `ghcr.io/cirruslabs/ubuntu:latest` — **Ubuntu 24.04.4 LTS, aarch64**, kernel
//! `7.0.0-30-generic`, 10 vCPU / 16 GB, **no X11 or Wayland display at all**
//! (`DISPLAY=Err(NotPresent)` in the host's own log). The binary was built in
//! that guest from the exact pin this tree resolves:
//! `github:NixOS/nixpkgs/549bd84d6279f9852cae6225e372cc67fb91a4c1#rustdesk` →
//! `/nix/store/f54i7qhz7p2bk4q70w5hdhb2415nlvg3-rustdesk-1.4.6`, whose
//! `--version` prints `1.4.6`. A Python process bound UDP+TCP on the configured
//! rendezvous endpoint and logged every byte, standing in for hbbs without
//! speaking its protocol.
//!
//! 1. **The seeded config is read, and `custom-rendezvous-server` is honoured.**
//!    The host logged `start rendezvous mediator of 127.0.0.1:21116` and `start
//!    udp: 127.0.0.1:21116` (`src/rendezvous_mediator.rs:401`, `:159`), held
//!    `ESTAB 127.0.0.1:<eph> -> 127.0.0.1:21116`, and sent a `RegisterPk`
//!    datagram there every 3-4 s. It never contacted `rs-ny.rustdesk.com`.
//!    `verification-method = 'use-permanent-password'` survived RustDesk's own
//!    rewrite of `RustDesk2.toml`.
//! 2. **The seeded plaintext password becomes the permanent password.**
//!    `password = "ah-probe-pw-42"` was re-stored as
//!    `password = '00mQRh6P2SOdXsH78lP54arNgn0GVZq8a9tsJvlLhz'`, which
//!    decrypts — libsodium `secretbox`, key = the machine uuid padded to 32
//!    bytes, zero nonce (`password_security.rs:210`-`:218`) — back to exactly
//!    `ah-probe-pw-42`. So the plaintext seed is accepted once and
//!    self-encrypts, as the source said. A viewer authenticating with it was
//!    *not* measurable then, for want of a real hbbs + hbbr and a client; it
//!    was measured on 2026-09-22 and the answer is yes — see finding 9.
//! 3. **The RustDesk id is machine-wide, not per-session, unless it is seeded.**
//!    With no `id` in the seed, `--get-id` answered `199058877` — and that is
//!    `Config::get_auto_id` hashing the NIC MAC (`config.rs:906`-`:925`): the
//!    guest's `7a:79:ab:dd:65:bd` gives `0xabdd65bd & 0x1FFFFFFF = 199058877`,
//!    computed independently. Two hosts started under two *different*
//!    `XDG_CONFIG_HOME`s wrote a byte-identical `enc_id`
//!    (`00Su7bsfoHmFjknu/7iM3EEIh2xCUe/JzvrA==`, decrypting to `199058877`).
//!    Per-session state dirs therefore do **not** give per-session ids.
//! 4. **A seeded plaintext `id` *is* kept, including a non-numeric one.**
//!    Seeding `id = "ah-desktop-probe-1"` made `--get-id` answer
//!    `ah-desktop-probe-1`, and the host registered under that exact string:
//!    the observer's 90-byte datagram carries
//!    `0a 12 61 68 2d 64 65 73 6b 74 6f 70 2d 70 72 6f 62 65 2d 31` — protobuf
//!    field 1, length 0x12, `"ah-desktop-probe-1"`. `id = "123456789"` behaved
//!    the same. In every case `Config::load` re-stored it **encrypted**: the
//!    plaintext `id` key is gone from `RustDesk.toml` afterwards and `enc_id`
//!    holds a version-`00` ciphertext that decrypts back to the seed
//!    (`config.rs:605`-`:610`). Whether a real hbbs *accepts* such a
//!    registration was not measurable here — the observer above is not hbbs —
//!    and that gap is now closed by finding 8.
//! 5. **CONTRADICTION — `--get-id` does not need a running host.** The source
//!    note here previously said it "is a probe against a live host, not
//!    something derivable here", because `core_main.rs:453`-`:455` calls
//!    `crate::ipc::get_id()`. Measured: with **no** `rustdesk` process on the
//!    box at all, and again after every host had exited, `--get-id` answered
//!    `199058877` immediately. `ipc::get_id` (`src/ipc.rs:1228`-`:1242`) asks
//!    the *root service* over the `_service` IPC and **falls back to
//!    `Config::get_id()`** — the local config — when that fails. So the id is
//!    readable from the session's own config root, which is what
//!    [`RustdeskProvider::dialable_id`] does.
//! 6. **CONTRADICTION — a second host does not merely die; it kills the first.**
//!    The source note here said the second session's host dies at startup and
//!    left the incumbent's survival implied. Measured, twice, with two distinct
//!    `XDG_CONFIG_HOME`s: the second host exits `255` with
//!    `Failed to start ipc server at path /tmp/RustDesk/ipc: Address already in
//!    use (os error 98)` and `ipc is occupied by another process, try kill it`
//!    — **and in the same millisecond the first host logs `Receive close
//!    message` and exits too**, leaving *neither* host running and a stale
//!    `/tmp/RustDesk/ipc` + `ipc.pid` behind. That is deliberate upstream
//!    behaviour, not a race: `start_server`'s failure arm runs
//!    `stop_main_window_process` *before* `std::process::exit(-1)`
//!    (`src/server.rs:593`-`:598`), and that function connects to the incumbent
//!    IPC and sends `Data::Close` (`src/server.rs:820`-`:826`, with the comment
//!    "this may also kill another --server process, but --server usually can be
//!    auto restarted by --service, so it is ok"); the incumbent's handler exits
//!    the process (`src/ipc.rs:539`-`:545`, `EXIT_RECV_CLOSE` defaults true at
//!    `:46`). Nothing restarts it here, because this deployment runs no root
//!    `--service`.
//!
//!    This is why `session_remote_view::start_surface` refuses to start a
//!    RustDesk host while *another* session already has a live one. Without
//!    that refusal, `ah desktop session remote-view start --session B` destroys
//!    session A's remote view and then fails, which is strictly worse than
//!    declining.
//! 7. **Headlessness is not a blocker for the host itself.** With no display,
//!    the host ran, registered and stayed up; only a forked tray/GUI child died
//!    (`Gtk-WARNING **: cannot open display`), leaving one reaped `<defunct>`
//!    entry that the main process owns. Screen capture was not exercised.
//!    *Headlessness **is** a blocker for the session a viewer asks for* — see
//!    finding 11, which was measured later and is the thing that actually
//!    stops a remote view on a box like this one.
//!
//! # What a live hbbs + hbbr + viewer actually did
//!
//! Findings 8-11 were **measured on 2026-09-22/23** against the real topology
//! the findings above could only stand in for: `rustdesk-server` **1.1.14**
//! (`hbbs` + `hbbr`, `/nix/store/vymb9zdj7mr2qyaqnivr5pd3ppfkpis6-rustdesk-server-1.1.14`,
//! from the same pin), the host still being
//! `/nix/store/f54i7qhz7p2bk4q70w5hdhb2415nlvg3-rustdesk-1.4.6` seeded by the
//! functions in this file, and a real RustDesk viewer. The guest was a fresh
//! throwaway `tart` clone of `ghcr.io/cirruslabs/ubuntu:latest` — **Ubuntu
//! 24.04.4 LTS, aarch64**, kernel `7.0.0-30-generic`, 8 vCPU / 12 GB.
//!
//! *The viewer could not be the packaged binary, and that is itself a finding.*
//! `pkgs.rustdesk` on `aarch64-linux` builds the **sciter** UI, and sciter
//! cannot render RustDesk's remote-session window on that arch: every
//! `rustdesk --connect` run died with `Got signal 11` inside
//! `libsciter-gtk.so` (`SciterLoadFile_api` → `html::view::load_url` →
//! `tis::ElementCreatorCtx::set_attributes`) about 10 ms after start — before
//! any `LoginRequest` is sent, and *independently of the connection*, since it
//! reproduced against an id that does not exist. The no-argument `index.html`
//! window renders fine in the same environment, so this is `remote.html`
//! specifically, not a missing display or GL. The viewer half therefore used
//! **upstream's own official aarch64 Linux build** — the Flutter one,
//! `rustdesk-1.4.6-aarch64.deb`, sha256
//! `d767b042c53a169f4bc6273d884a238fc44501a9fda2095fb05820dfc538b34c` — with
//! its systemd unit disabled so no root `--service` could touch the seeded
//! config. The *host* under test was the pinned nixpkgs build throughout.
//!
//! 8. **A real hbbs accepts a non-numeric id, and routes a viewer to it.**
//!    This closes the question finding 4 could not. With `id =
//!    "ah-desktop-probe-1"` seeded, hbbs logged
//!    `INFO [src/peer.rs:102] update_pk ah-desktop-probe-1
//!    [::ffff:127.0.0.1]:50746 b"4700cb7f…" b"D>\x8al…"` and its `peer` table
//!    held one row, `ah-desktop-probe-1|32|2026-09-22 23:36:21|{"ip":"::ffff:127.0.0.1"}`
//!    — the id stored verbatim, not normalised or rejected. A viewer then
//!    dialled that exact string and was routed to the host:
//!    `#1 TCP punch attempt with 127.0.0.1:41357, id: ah-desktop-probe-1`,
//!    `TCP Hole Punched ah-desktop-probe-1 = 127.0.0.1:44391`,
//!    `TCP punch secure_connection ok`; the host answered
//!    `Handle intranet from 127.0.0.1:41357`, `Server listening on:
//!    127.0.0.1:44391`, `#1569 Connection opened from 127.0.0.1:41357`. The
//!    control — the default machine-derived numeric id, nothing seeded — behaves
//!    identically (`update_pk 199058877`, `TCP Hole Punched 199058877 =
//!    127.0.0.1:45639`). **So a per-session RustDesk id is available if it is
//!    ever wanted.** This provider still *reads* the id rather than seeding one,
//!    but the reason is no longer "the server might reject it": it is that
//!    upstream allows one live host per box anyway (finding 6), which makes a
//!    per-session id buy nothing until that ceiling is lifted. See
//!    [`RustdeskProvider::dialable_id`].
//! 9. **The seeded permanent password authenticates a viewer with no human
//!    approval.** With `verification-method = "use-permanent-password"` and
//!    `password = "ah-probe-pw-42"` — the exact bytes
//!    [`rustdesk_server_config`] and [`rustdesk_identity_config`] render — a
//!    viewer given that password got *past* login unattended: nothing was
//!    clicked anywhere, and the host's reply was the substrate refusal of
//!    finding 11.
//!
//!    *The argument is differential, and it has to be —* do **not** restate it
//!    as "that message is only reachable after `validate_password()`". It is
//!    sent from `send_logon_response_and_keep_alive`, which has **five** call
//!    sites (`connection.rs:563`, `:2317`, `:2355`, `:2375`, `:2428`), and one
//!    of them, `:563`, is `ipc::Data::Authorize` from the connection manager —
//!    *the human clicking Accept*. Reaching the refusal therefore proves
//!    authentication only together with the observation that nothing was
//!    clicked. What carries the weight instead is the **pair** of runs: the
//!    branch at `:2338` is `if !self.validate_password()`, whose two arms are
//!    mutually exclusive — `LOGIN_MSG_PASSWORD_WRONG` at `:2341` when it fails,
//!    `send_logon_response_and_keep_alive` at `:2355` when it succeeds — and
//!    the *only* thing that differed between the run answered `Wrong password`
//!    and the run answered with the display-server refusal was the password.
//!    That is the password check flipping, and nothing else in the file
//!    produces that pairing. (The other three call sites are each behind a
//!    prior authenticated session: `:2317` is `is_recent_session`, itself a
//!    `validate_one_password` against a cached session password (`:2005`-
//!    `:2026`); `:2375` needs `require_2fa`, set by a completed password login;
//!    `:2428` needs a `SWITCH_SIDES_UUID` from an established session.)
//!
//!    The three controls separate the result from every other outcome, and all
//!    four were read off the viewer's own dialog:
//!    - token host + **correct** password → past login (finding 11's message).
//!    - token host + **wrong** password → `Wrong password — Do you want to
//!      enter again?` (`LOGIN_MSG_PASSWORD_WRONG`).
//!    - **no-token** host + no password → `Password required — Verify RustDesk
//!      password`, an input box: a human.
//!    - **no-token** host + the would-be password → `Wrong password`.
//!
//!    **CONTRADICTION — a token-less host is not click-gated, it is
//!    OTP-gated.** The note beside `access_token` used to say that with no
//!    token there is "no valid password at all", so `approve-mode`'s default
//!    `Both` demands a human click (`connection.rs:2300`-`:2303`) and "nothing
//!    could connect". Measured, the token-less host answered **`Wrong
//!    password`** — i.e. it took the *password* branch, so
//!    `has_valid_password()` was **true**. It is true because with
//!    `verification-method` unset the default is `UseBothPasswords`, which
//!    leaves `temporary_enabled()` on (`password_security.rs:42`-`:51`,
//!    `:72`-`:75`), and the host mints a six-character one-time password. The
//!    conclusion survives — a token-less host still cannot be connected to
//!    unattended, because the only credential it will accept is an OTP shown on
//!    its own screen — but the mechanism recorded here was wrong, and the real
//!    reason to pin `use-permanent-password` is the one already given: to stop
//!    that OTP from being a second key to an unattended host.
//! 10. **A viewer must be given the hbbs *public key*, and this provider does
//!     not surface it.** A stock `hbbs` with no `-k` does **not** run keyless:
//!     `main.rs:35` passes `get_arg_or("key", "-")`, and `get_server_sk` turns
//!     `"-"` into the generated `id_ed25519` pair and sets the licence key to its
//!     public half (`rendezvous_server.rs:1183`-`:1207`) — the server logs
//!     `Key: <base64>` on every start. `handle_punch_hole_request` then refuses
//!     any request whose `licence_key` differs
//!     (`rendezvous_server.rs:682`-`:688`, `LICENSE_MISMATCH`). Measured both
//!     ways on the same running host: a viewer with no `key` option got
//!     `Connection closed: Key mismatch(2)` and never reached the host; the same
//!     viewer with `key = "<hbbs id_ed25519.pub>"` in its `RustDesk2.toml` was
//!     routed straight through. The asymmetry matters and was measured too: the
//!     **host** needs no key — it registered (`update_pk`) and was reachable with
//!     exactly the keyless `RustDesk2.toml` this file renders. So the key is a
//!     *viewer*-side credential, which is why nothing here writes one; but it
//!     means the practical answer to "what does a viewer need?" is **four**
//!     things, and the surface publishes three: the rendezvous endpoint
//!     (`server_endpoint`), the id (`dialableId`), the permanent password
//!     (`access_token`) — **and hbbs's public key, which comes from whoever runs
//!     hbbs and appears nowhere in this provider's vocabulary.**
//! 11. **On a substrate with no graphical seat session, an authenticated viewer
//!     is still refused — by the host, after login.** Every remote-control login
//!     on the measurement guest ended at
//!     `Login error: Unsupported display server type "tty", x11 or wayland
//!     expected`. That string is `connection.rs:1562`-`:1574`, inside
//!     `send_logon_response_and_keep_alive`, guarded by `is_remote()`; it
//!     compares `platform::linux::get_display_server()` against `x11`/`wayland`.
//!     `DISPLAY` is not one of that function's inputs: setting it to a private
//!     `Xvfb` changed nothing — the host logged `DISPLAY=Ok(":98")` and refused
//!     identically. This is *not* a credential failure and must not be read as
//!     one: it is reached only after the password was accepted.
//!
//!     *What the refusal actually keys off was read from the pinned source
//!     afterwards, and it is not what the first write-up of this finding said.*
//!     `get_display_server` (`hbb_common/src/platform/linux.rs:135`-`:188`) is
//!     not a pure logind probe. It short-circuits on
//!     `RUSTDESK_FORCED_DISPLAY_SERVER` (`:137`); and where logind *does*
//!     answer, `get_display_server_of_session` **discards** a `Type=` of `tty`
//!     (or empty, or `unspecified`) and returns `XDG_SESSION_TYPE` instead when
//!     that variable is set (`:179`-`:186`), falling back to `x11` when it is
//!     not. The seat-less path does the same (`:160`-`:161`). So the literal
//!     string `"tty"` can only have come **out of `XDG_SESSION_TYPE`** — which
//!     the host inherited from the ssh session that started it, because
//!     [`rustdesk_env`] then set only `XDG_CONFIG_HOME` and passed everything
//!     else through. The gate is therefore a property of *the environment this
//!     provider hands the host*, not a ceiling of the substrate: declaring
//!     `XDG_SESSION_TYPE=x11` (or forcing `RUSTDESK_FORCED_DISPLAY_SERVER`)
//!     would pass it. That prediction was tested on 2026-09-23 and is finding
//!     12; [`rustdesk_env`] no longer passes the caller's session type through
//!     unexamined.
//!
//!     Note also what this finding does *not* say, because the earlier write-up
//!     read as if it did: `DISPLAY` being irrelevant is a statement about
//!     `get_display_server`, which never reads it. It is not a statement about
//!     capture, which does.
//!
//! # What declaring the session type actually did
//!
//! Finding 12 was measured on **2026-09-23** on a fresh throwaway `tart` clone
//! of `ghcr.io/cirruslabs/ubuntu:latest` — Ubuntu 24.04 aarch64, kernel
//! `7.0.0-30-generic`, 8 vCPU / 10 GB — with the same components as findings
//! 8-11: `hbbs` + `hbbr` **1.1.14**
//! (`/nix/store/vymb9zdj7mr2qyaqnivr5pd3ppfkpis6-rustdesk-server-1.1.14`), the
//! host being
//! `/nix/store/f54i7qhz7p2bk4q70w5hdhb2415nlvg3-rustdesk-1.4.6` — the same store
//! path as before, from the same pin — and upstream's official Flutter
//! `rustdesk-1.4.6-aarch64.deb` as the viewer, its systemd unit masked. The
//! host was seeded and launched with the files, argv and environment
//! [`rustdesk_args`], [`rustdesk_env`], [`rustdesk_server_config`] and
//! [`rustdesk_identity_config`] render, dumped from this crate rather than
//! retyped, and it was spawned from an ssh shell whose own `XDG_SESSION_TYPE`
//! was `tty` and which had no `DISPLAY` — the non-graphical parent the whole
//! question is about.
//!
//! *One deliberate deviation:* `hbbs` was run with an **empty** `KEY`, which
//! disables the licence check at the source (`rendezvous_server.rs:682` guards
//! it with `if !key.is_empty()`). Finding 10's method — seeding hbbs's public
//! key into the *viewer's* `RustDesk2.toml` — is not usable when the viewer
//! shares a box with the host under test: `rustdesk --connect` talks to whatever
//! owns `/tmp/RustDesk/ipc`, which is that host, and pulls its options back over
//! the socket. The viewer's seeded `key` was observed being replaced (and the
//! host's `verification-method`/`local-ip-addr` imported) before the first
//! punch-hole request, giving `Connection error — Key mismatch`. The licence key
//! is orthogonal to the gate below — it is refused by hbbs, before the host sees
//! anything — and finding 10 already settled it.
//!
//! 12. **Declaring the session type is what admits the viewer, and behind an X
//!     display it yields a real frame.** Three runs, same guest, same binaries,
//!     same seeded config, differing *only* in what [`rustdesk_env`] emitted:
//!
//!     - **No declaration** (`XDG_CONFIG_HOME` alone, as this file used to
//!       emit) — with a live `Xvfb` at `:98` on the same box, confirmed by
//!       `xdpyinfo` (`X.Org version: 21.1.11`, `name of display: :98`). The
//!       viewer's own dialog: **`Login error — Unsupported display server type
//!       "tty", x11 or wayland expected`**. The display existed; the host was
//!       never told about it, so it reported the ssh session's `tty`. This
//!       reproduces finding 11 and isolates its cause: the refusal survives the
//!       presence of a display, and dies with the declaration.
//!     - **`DISPLAY=:98` + `XDG_SESSION_TYPE=x11`** — no dialog at all. The
//!       viewer window showed **the host's `:98` screen**, and it was live: at
//!       35 s it carried an `xterm` printing timestamps up to `01:55:31`, at
//!       60 s the same window up to `01:56:01`, and an `import -display :98`
//!       taken on the host at that instant shows the identical content. The
//!       viewer logged `EventToUI_Texture display:0` / `setTextureType:
//!       display=0`. **So the gate was the only thing between an authenticated
//!       viewer and a frame**, and capture against an `Xvfb` works — the
//!       question finding 11 left open.
//!     - **`WAYLAND_DISPLAY=<socket>` + `XDG_SESSION_TYPE=wayland`**, against a
//!       real headless `sway` (`WLR_BACKENDS=headless`, `WLR_RENDERER=pixman` —
//!       the same spelling `linux_substrate.rs:420`-`:432` uses) publishing
//!       `/run/user/1000/ahwl/wayland-1`. The `tty` refusal is **gone**; the
//!       viewer fails at the *next* step instead: **`Login error — No such
//!       interface "org.freedesktop.portal.ScreenCast" on object at path
//!       /org/freedesktop/portal/desktop`**. That is not the declaration being
//!       wrong — a compositor really was at that socket — it is the measurement
//!       image lacking a working screencast portal:
//!       `xdg-desktop-portal-wlr` logged `pipewire: couldn't connect to
//!       context` and `xdpw: failed to initialize screencast`, so the interface
//!       was never exported. **Wayland capture therefore needs
//!       pipewire + `xdg-desktop-portal-wlr` actually running in the session,
//!       which is the image's job and not this provider's**; the X11 arm needs
//!       only the X server. The failure is now specific and actionable rather
//!       than a blanket refusal, which is the whole point of declaring what is
//!       true instead of what is convenient.
//!
//!     What this does **not** license is declaring a session type with nothing
//!     behind it. [`rustdesk_env`] emits the pair only when it was given a
//!     display, and the display comes from the session's own persisted
//!     [`DesktopSession::display_handle`] — see
//!     [`RustdeskProvider::with_session_display`].
//!
//! One thing was **attempted and remains unanswered**, and is named here so it
//! is not mistaken for settled:
//!
//! - **The relay path was never established, and the cause was not isolated.**
//!   Forcing it (`ALWAYS_USE_RELAY=Y` on hbbs, plus host and viewer reaching
//!   hbbs from different source addresses so its same-IP "intranet" shortcut —
//!   `Handle intranet` — does not fire) got as far as
//!   `create_relay requested … relay_server: 127.0.0.1:21117 … secure: true` on
//!   the host and `relay requested from peer` on the viewer, then failed with
//!   `Failed to create relay connection … Failed to receive public key`, while
//!   `hbbr` logged nothing at all. It is **not** the missing `key`: the run was
//!   repeated with `key` seeded into the host's `RustDesk2.toml` and failed
//!   byte-identically, which matches `hbbr`'s own default — `hbbr.rs:40`-`:42`
//!   falls back to an *empty* `KEY`, and `relay_server.rs:430` only checks a
//!   non-empty one. Everything above was therefore measured over the
//!   direct/`intranet` path.
//!
//! Screen capture *was* exercised on 2026-09-23, and is finding 12: a frame of
//! the host's X display reached the viewer. Wayland capture reached the
//! screencast portal and stopped there, for an image reason named in that
//! finding.
//!
//! Still **settled from upstream source and not measured**: a root `rustdesk
//! --service` on the same box overwrites the seeded config, because
//! `sync_and_watch_config_dir` (`src/server.rs:724`, applying at `:745`-`:755`)
//! pulls `Config`/`Config2` from the root service over the `_service` IPC. The
//! measurement host ran no such service; the host's own log shows it trying
//! (`#N try: failed to connect to ipc_service`) and continuing without one.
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
//! Those same functions produced the files and argv used in the measurement
//! above, rather than a hand-written approximation of them.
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
use ah_proc_contain::ReapOnDrop;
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
/// still cannot both survive, and starting a second one *kills the first* —
/// see the module docs, measured finding 6.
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

/// The display server a RustDesk host is being pointed at, as this provider was
/// able to observe it.
///
/// This is [`session::SessionDisplay`](super::session::SessionDisplay) under a
/// provider-local name, and deliberately *not* a second type with a second
/// classification rule. It used to be one: this module open-coded the same
/// `starts_with(':')` test that `convenience`, `actions` and `capture` each
/// open-coded too, and all five shared a bug none of them could fix alone — a
/// host-qualified `DISPLAY` such as the `localhost:10.0` that ssh X-forwarding
/// produces was classified as Wayland. Two rules would have meant a session
/// whose remote view is pointed at one display while its screenshots come from
/// another, so there is now one, owned by the module that *writes* the handle.
/// See [`SessionDisplay::from_session_handle`](super::session::SessionDisplay::from_session_handle).
pub(crate) use super::session::SessionDisplay as HostDisplay;

/// Build the RustDesk host environment (pure; testable).
///
/// `XDG_CONFIG_HOME` points at the per-session state directory. RustDesk
/// resolves its config root from it through `directories_next` (upstream
/// `hbb_common/src/config.rs:662`, `directories-next-2.0.0/src/lin.rs:61`), and
/// reads **no other environment variable** anywhere in its *config* layer.
///
/// # Why a session type is declared, and only sometimes
///
/// RustDesk's config layer is not the only thing in the host that reads the
/// environment. `send_logon_response_and_keep_alive` refuses every
/// *authenticated* remote-control login whose
/// `platform::linux::get_display_server()` is neither `x11` nor `wayland`
/// (`src/server/connection.rs:1562`-`:1574`), and that function
/// (`hbb_common/src/platform/linux.rs:135`-`:188`) answers from
/// **`XDG_SESSION_TYPE`** whenever logind cannot: the seat-less path reads it
/// directly (`:160`-`:161`), and `get_display_server_of_session` *discards* a
/// logind `Type=` of `tty`, empty or `unspecified` and reads it instead
/// (`:179`-`:186`). A host spawned from an ssh session therefore inherits
/// `XDG_SESSION_TYPE=tty` and refuses every viewer that has just successfully
/// authenticated — measured, twice, in the module docs' finding 11.
///
/// So the missing variable is `XDG_SESSION_TYPE`, and this function declares
/// it — but **only when it was given a display to name**, and it names that
/// display in the same breath (`DISPLAY` or `WAYLAND_DISPLAY`). Three things
/// make that the truthful thing to assert rather than merely the effective one:
///
/// - **It answers the question RustDesk is actually asking.** `XDG_SESSION_TYPE`
///   is the freedesktop variable by which the thing that *constructed* a session
///   tells that session's processes what kind of session it is, and RustDesk
///   consults it only in the case where logind has declined to say — i.e.
///   exactly when the caller is the only one who knows. This provider is that
///   caller: the display named here is the session's own, carried from
///   [`DesktopSession::display_handle`] through
///   [`RustdeskProvider::with_session_display`]. Declaring it is answering, not
///   overriding: where logind *does* report a graphical seat session, upstream
///   returns that and this declaration is inert.
/// - **It is the declaration this tree already makes.** `LinuxSubstrate` exports
///   `WAYLAND_DISPLAY` together with `XDG_SESSION_TYPE=wayland` to every child
///   it launches (`linux_substrate.rs:167`-`:201`), and `convenience.rs:655`-
///   `:662` re-applies the same pair from the persisted handle. A RustDesk host
///   that is handed the same pair is being told what every other client of that
///   session is told.
/// - **`RUSTDESK_FORCED_DISPLAY_SERVER` is not used, deliberately.** It would be
///   cheaper — one variable, no display needed — and it is the wrong tool: it
///   short-circuits `get_display_server` before the logind probe
///   (`linux.rs:136`-`:139`), so it overrides even a box that *does* have a real
///   graphical seat session, and it asserts a display server rather than a
///   display. It is an override; `XDG_SESSION_TYPE` is an answer.
///
/// # Why nothing is declared without a display
///
/// `None` emits `XDG_CONFIG_HOME` and nothing else, leaving the host to report
/// the truth and the viewer to be refused with the accurate reason. That is not
/// timidity. Passing the gate with no display behind it does not produce a
/// remote view — it produces a viewer that is *admitted* and then handed
/// whatever a capture against a nonexistent display yields, which is a worse
/// failure and a later one. The refusal at login at least names its cause.
///
/// Starting a display is not this provider's job either: the display belongs to
/// the desktop session (`LinuxSubstrate` starts headless sway;
/// `linux_substrate.rs:223`-`:322`), and a remote *view* of a session must show
/// that session, not a second display this provider invented for itself.
pub(crate) fn rustdesk_env(
    state_dir: &Path,
    display: Option<&HostDisplay>,
) -> Vec<(String, String)> {
    let mut env = vec![(
        "XDG_CONFIG_HOME".to_string(),
        state_dir.to_string_lossy().into_owned(),
    )];
    match display {
        Some(HostDisplay::X11(value)) => {
            env.push(("DISPLAY".to_string(), value.clone()));
            env.push(("XDG_SESSION_TYPE".to_string(), "x11".to_string()));
        }
        Some(HostDisplay::Wayland(value)) => {
            env.push(("WAYLAND_DISPLAY".to_string(), value.clone()));
            env.push(("XDG_SESSION_TYPE".to_string(), "wayland".to_string()));
        }
        None => {}
    }
    env
}

/// Build the argument vector that asks RustDesk for its id (pure; testable).
///
/// `--get-id` is matched as `args[0]` and prints the id on stdout
/// (`src/core_main.rs:453`-`:455`). It does **not** require a running host:
/// `ipc::get_id` (`src/ipc.rs:1228`-`:1242`) tries the root service's
/// `_service` IPC and falls back to `Config::get_id()`, which reads — and if
/// necessary generates — the id in whatever config root `XDG_CONFIG_HOME`
/// names. Measured on the Linux guest described in the module docs: it
/// answered with no `rustdesk` process on the box at all. See finding 5.
pub(crate) fn rustdesk_get_id_args() -> Vec<String> {
    vec!["--get-id".to_string()]
}

/// The longest id this provider will believe. RustDesk's own ids are 9 digits;
/// a seeded one is arbitrary but bounded by `ENCRYPT_MAX_LEN`. This exists to
/// stop a runaway binary's output from being persisted into the registry as if
/// it were an address.
const MAX_DIALABLE_ID_LEN: usize = 128;

/// Extract the RustDesk id from `--get-id`'s stdout (pure; testable).
///
/// The last non-empty line, if it looks like an id at all. The *last* line
/// rather than the first because a Nix-wrapped binary may print its own
/// noise first; a single trailing `println!` is what upstream emits. Anything
/// containing whitespace or control characters, or longer than
/// [`MAX_DIALABLE_ID_LEN`], is rejected rather than recorded — a surface that
/// advertises garbage as its address is worse than one that admits it does not
/// know.
pub(crate) fn parse_get_id_output(stdout: &str) -> Option<String> {
    let candidate = stdout.lines().map(str::trim).rfind(|line| !line.is_empty())?;
    if candidate.len() > MAX_DIALABLE_ID_LEN {
        return None;
    }
    if candidate.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    Some(candidate.to_string())
}

/// How long the id probe is given before it is killed. Generous next to the
/// measured sub-second answer, but bounded: `ipc::get_id` makes a 1000 ms IPC
/// connect attempt before falling back, and a status verb must not hang on a
/// wedged binary.
const GET_ID_TIMEOUT: Duration = Duration::from_secs(5);

/// Ask the RustDesk binary for the id a viewer must dial, reading the config
/// root `state_dir` names.
///
/// Returns `None` when the binary cannot be run, exits non-zero, outstays
/// [`GET_ID_TIMEOUT`], or prints nothing that looks like an id. This is
/// deliberately best-effort: the host process is already running and gating its
/// registration on a probe would trade a working surface for an unknown
/// address.
///
/// `display` is threaded through only so this probe runs in the *same*
/// environment as the host whose id it is reading. `--get-id` itself needs no
/// display — it reads the config root — but a probe that ran in a different
/// environment from the process it describes would be a second thing to reason
/// about for no benefit.
pub(crate) fn rustdesk_dialable_id(
    executable: &Path,
    state_dir: &Path,
    display: Option<&HostDisplay>,
) -> Option<String> {
    // Collect stdout through a file rather than `output()`, so the wait can be
    // bounded: `wait_with_output` cannot be polled.
    let capture = tempfile::NamedTempFile::new().ok()?;
    let sink = capture.reopen().ok()?;

    let mut cmd = Command::new(executable);
    cmd.args(rustdesk_get_id_args())
        .stdin(Stdio::null())
        .stdout(Stdio::from(sink))
        .stderr(Stdio::null());
    for (key, value) in rustdesk_env(state_dir, display) {
        cmd.env(key, value);
    }

    let mut child = cmd.spawn().ok()?;
    let deadline = Instant::now() + GET_ID_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(POLL_INTERVAL),
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    parse_get_id_output(&std::fs::read_to_string(capture.path()).ok()?)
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

/// Create `path` exclusively with mode `0600` and write `contents`: never
/// through a link or over a file already in its place, and a password never
/// has a window at a wider mode (SEC-497).
fn create_private(path: &Path, contents: &str) -> Result<(), String> {
    use std::io::Write;

    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts
        .open(path)
        .map_err(|e| format!("failed to create {}: {e}", path.display()))?;
    file.write_all(contents.as_bytes())
        .map_err(|e| format!("failed to write {}: {e}", path.display()))
}

/// Materialise the config a `rustdesk --server` host will read, into a config
/// dir that must not exist yet.
///
/// Both files are written fresh on every start, and nothing that was there
/// before is kept (SEC-497). `RustDesk.toml` used to be kept when present, to
/// preserve the id and signing key pair a host writes into it after its first
/// run (`hbb_common/src/config.rs:590`-`:601`, `:190`, `:974`-`:995`). That is
/// what let a file planted in a shared temp dir decide the host's permanent
/// password: the "earlier start" it trusted could be anybody's. A fresh file
/// costs little: without a seeded id the host derives it from the NIC MAC, so
/// the id a viewer dials is the same, and only the key pair is new; the
/// permanent password is exactly this start's token, or none.
fn seed_rustdesk_config(state_dir: &Path, config: &RemoteViewConfig) -> Result<(), String> {
    let dir = rustdesk_config_dir(state_dir);
    create_private_dir(&dir)?;

    create_private(
        &dir.join(RUSTDESK_SERVER_CONFIG_FILE),
        &rustdesk_server_config(config),
    )
    .map_err(|e| format!("the RustDesk server config: {e}"))?;

    if let Some(identity) = rustdesk_identity_config(config) {
        create_private(&dir.join(RUSTDESK_IDENTITY_CONFIG_FILE), &identity)
            .map_err(|e| format!("the RustDesk identity config: {e}"))?;
    }

    Ok(())
}

/// Create `dir` with mode `0700`, failing if anything is already in its
/// place (SEC-497).
fn create_private_dir(dir: &Path) -> Result<(), String> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir).map_err(|e| {
        format!(
            "failed to create the RustDesk directory {}: {e}",
            dir.display()
        )
    })
}

/// Refuse `base` unless it is a real directory owned by this user that nobody
/// else can enter (checked with `lstat`, so a link in its place is refused, not
/// followed), creating it `0700` when it is missing; its parent must exist
/// (SEC-497).
fn ensure_private_base(base: &Path) -> Result<(), String> {
    ah_domain_types::private_dir::ensure_private_dir(base).map_err(|e| {
        format!(
            "the RustDesk state base {} is not private: {e}",
            base.display()
        )
    })
}

/// Make this start's state dir under the (private) `base`: whatever an earlier
/// start of the same session left there is removed — only the operator can
/// have put it there, because the base is private — and the dir is created
/// afresh, `0700` (SEC-497).
fn fresh_state_dir(base: &Path, host_id: &str) -> Result<PathBuf, String> {
    ensure_private_base(base)?;
    let state_dir = rustdesk_state_dir(base, host_id);
    match std::fs::symlink_metadata(&state_dir) {
        Ok(meta) if meta.file_type().is_dir() => std::fs::remove_dir_all(&state_dir),
        Ok(_) => std::fs::remove_file(&state_dir),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
    .map_err(|e| {
        format!(
            "failed to clear the previous RustDesk state dir {}: {e}",
            state_dir.display()
        )
    })?;
    create_private_dir(&state_dir)?;
    Ok(state_dir)
}

/// Where per-session RustDesk state dirs are made by default, created if
/// needed: `rustdesk` under the user's private runtime base
/// ([`ah_domain_types::private_dir::private_runtime_subdir`]:
/// `$XDG_RUNTIME_DIR`, else `<temp>/ah-runtime-<uid>`, each refused unless it
/// is the user's own `0700` directory), never the shared temp dir itself
/// (SEC-497).
pub(crate) fn default_state_base() -> Result<PathBuf, String> {
    ah_domain_types::private_dir::private_runtime_subdir(&["rustdesk"])
        .map_err(|e| format!("no private directory for the RustDesk host state: {e}"))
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
    /// Base directory under which each session's RustDesk state dir is made;
    /// `None` for [`default_state_base`].
    state_base: Option<PathBuf>,
    config: Option<RemoteViewConfig>,
    /// How long `start` gives a freshly spawned host to prove it survived
    /// startup. [`STARTUP_SETTLE`] in production; overridable for tests that
    /// must observe the "the host died" branch deterministically.
    startup_settle: Duration,
    state: RemoteViewConnectionState,
    /// A reap-on-drop handle: once `session_remote_view::start_surface` lets
    /// the provider go, the host is reaped when a pid-only teardown ends it
    /// (`specs/Auto-Daemonization.md` § "Reaping what a long-lived process
    /// spawns"). [`RemoteViewOperations::stop`] still reaps it through the
    /// handle.
    child: Option<ReapOnDrop>,
    host_pid: Option<u32>,
    state_dir: Option<PathBuf>,
    /// The display the owning desktop session runs on, when the caller could
    /// name one. `None` means no display was seen, and the host is left to
    /// report the truth — see [`rustdesk_env`].
    session_display: Option<HostDisplay>,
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
            state_base: None,
            config: None,
            startup_settle: STARTUP_SETTLE,
            state: RemoteViewConnectionState::Disconnected,
            child: None,
            host_pid: None,
            state_dir: None,
            session_display: None,
        }
    }

    /// Point the host at the display the owning desktop session runs on.
    ///
    /// `handle` is a [`DesktopSession::display_handle`] verbatim; it is
    /// classified by [`HostDisplay::from_session_handle`], which answers `None`
    /// for the sentinels that name no display. A provider that is never given
    /// one declares no session type, which is the honest default for a caller
    /// that cannot see a display — see [`rustdesk_env`].
    ///
    /// The ambient environment is deliberately **not** consulted as a fallback.
    /// The `ah` process running `remote-view start` is an operator's shell,
    /// typically over ssh; its `DISPLAY`/`WAYLAND_DISPLAY` — if it has any at
    /// all — name the *operator's* desktop, not the session being served, and
    /// serving the wrong desktop is a worse answer than serving none. This
    /// mirrors [`WayvncProvider::with_session_env`], except that that provider
    /// does still fall back to the ambient `WAYLAND_DISPLAY`.
    pub fn with_session_display(mut self, handle: &str) -> Self {
        self.session_display = HostDisplay::from_session_handle(handle);
        self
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
        self.state_base = Some(base.into());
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

    /// The RustDesk id a viewer must dial to reach this session's host, or
    /// `None` if the provider has not started one or the probe failed.
    ///
    /// This closes the one thing the module docs used to record as unanswerable:
    /// the provider never learned the id, so it registered a remote-view surface
    /// with no address on it. It is answered by running `rustdesk --get-id`
    /// against *this session's* config root — see [`rustdesk_dialable_id`].
    ///
    /// Two measured facts shape this (module docs, findings 3-5 and 8):
    ///
    /// - The id is read, not imposed — but no longer because imposing one is
    ///   *risky*. A seeded plaintext `id` is honoured and is what the host
    ///   registers under, and on 2026-09-22 a real hbbs 1.1.14 was measured
    ///   storing a non-numeric one verbatim and routing a viewer that dialled
    ///   it (finding 8). So `host_id` *could* be forced to become the RustDesk
    ///   id. It is not, because the thing that would make a per-session id
    ///   worth having — more than one live host per box — is forbidden upstream
    ///   (finding 6), so seeding one would add a failure mode and buy nothing.
    ///   If that ceiling is ever lifted, this is the seam to change.
    /// - Without a seed the id is derived from the NIC MAC, so it is the
    ///   *machine's* id, not the session's: two sessions on one box would report
    ///   the same one. That is not the collision it looks like, because
    ///   upstream allows only one live host per box anyway (finding 6) and
    ///   `session_remote_view::start_surface` now enforces exactly that.
    ///
    /// The id is also only *part* of what a viewer needs. It must additionally
    /// be given the rendezvous endpoint, the permanent password, and hbbs's own
    /// public key — the last of which this provider never sees; see finding 10.
    pub(crate) fn dialable_id(&self) -> Option<String> {
        let state_dir = self.state_dir.as_ref()?;
        rustdesk_dialable_id(&self.executable, state_dir, self.session_display.as_ref())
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

        // A private base, and a state dir made fresh for this start: no config
        // anybody else could have placed survives into the host (SEC-497).
        let state_base = match &self.state_base {
            Some(base) => base.clone(),
            None => default_state_base()?,
        };
        let state_dir = fresh_state_dir(&state_base, &config.host_id)?;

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
        for (key, value) in rustdesk_env(&state_dir, self.session_display.as_ref()) {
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
        self.child = Some(ReapOnDrop::new(child));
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
        // The state dir holds the permanent password; it is not reused by a
        // later start (`fresh_state_dir`), so it goes with the host.
        if let Some(state_dir) = self.state_dir.take() {
            let _ = std::fs::remove_dir_all(&state_dir);
        }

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

    /// A temp dir only this user can enter. `tempfile` creates directories with
    /// the default mode (the umask's, typically `0755`), and a RustDesk state
    /// base must be private (SEC-497), so a test that uses one as a base — or as
    /// `XDG_RUNTIME_DIR` — makes it `0700` first.
    pub(super) fn private_tempdir() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700))
                .expect("make the temp dir private");
        }
        dir
    }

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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn the_access_token_never_appears_on_the_command_line() {
        let args = rustdesk_args(&cfg("s1", Some("hunter2")));
        assert!(
            !args.iter().any(|a| a == "hunter2" || a == "--password"),
            "token or --password leaked into argv: {args:?}"
        );
    }

    /// With no display to name, the environment is the per-session config root
    /// and **nothing else** — the host is left to report the truth.
    ///
    /// This is the successor to `rustdesk_env_is_only_the_per_session_config_root`,
    /// and it keeps that test's whole subject: RustDesk's *config* layer reads
    /// exactly one environment variable, and the two this provider used to emit
    /// are not read at all. At tag `1.4.6` the name `RENDEZVOUS_SERVER` does not
    /// occur in the Rust source (its sole tree occurrence is
    /// `.github/workflows/playground.yml:27`), and `RELAY_SERVER` occurs nowhere
    /// as a variable or identifier — only `OPTION_RELAY_SERVER`
    /// (`hbb_common/src/config.rs:2665`), which names a *config option*. So
    /// neither may be emitted as if it configured anything, and the exact
    /// equality below is what stops one coming back.
    ///
    /// What the predecessor additionally asserted — that a session type is
    /// *never* declared — is the clause that had to change, and the two tests
    /// below say what replaced it.
    #[test]
    #[serial_test::parallel(env)]
    fn without_a_display_rustdesk_env_is_only_the_per_session_config_root() {
        let state = PathBuf::from("/run/ah/ah-rustdesk-s1");
        assert_eq!(
            rustdesk_env(&state, None),
            vec![(
                "XDG_CONFIG_HOME".to_string(),
                "/run/ah/ah-rustdesk-s1".to_string()
            )]
        );
    }

    /// Given a display, the host is told **both** halves: where the display is,
    /// and what kind of session this is.
    ///
    /// The second half is what an authenticated viewer's admission turns on.
    /// `send_logon_response_and_keep_alive` refuses any remote-control login
    /// whose `get_display_server()` is neither `x11` nor `wayland`
    /// (`src/server/connection.rs:1562`-`:1574`), and that function answers from
    /// `XDG_SESSION_TYPE` whenever logind cannot — the seat-less path reads it
    /// directly (`hbb_common/src/platform/linux.rs:160`-`:161`) and
    /// `get_display_server_of_session` discards a `Type=` of `tty`/empty/
    /// `unspecified` and reads it instead (`:179`-`:186`). Measured on a Linux
    /// guest: without this pair the host inherits `XDG_SESSION_TYPE=tty` from
    /// the ssh session that spawned it and refuses every viewer *after* the
    /// password was accepted; with it, the same viewer is admitted.
    ///
    /// The exact equality is the point. Declaring a session type without naming
    /// the display it refers to would be an assertion with nothing behind it,
    /// and naming a display without the session type leaves the gate shut — the
    /// pair is the contract, in both orders of the match.
    #[test]
    #[serial_test::parallel(env)]
    fn a_display_is_declared_together_with_the_session_type_it_implies() {
        let state = PathBuf::from("/run/ah/ah-rustdesk-s1");
        assert_eq!(
            rustdesk_env(&state, Some(&HostDisplay::X11(":98".to_string()))),
            vec![
                (
                    "XDG_CONFIG_HOME".to_string(),
                    "/run/ah/ah-rustdesk-s1".to_string()
                ),
                ("DISPLAY".to_string(), ":98".to_string()),
                ("XDG_SESSION_TYPE".to_string(), "x11".to_string()),
            ]
        );
        assert_eq!(
            rustdesk_env(
                &state,
                Some(&HostDisplay::Wayland("/run/ah/s1/wayland-0".to_string()))
            ),
            vec![
                (
                    "XDG_CONFIG_HOME".to_string(),
                    "/run/ah/ah-rustdesk-s1".to_string()
                ),
                (
                    "WAYLAND_DISPLAY".to_string(),
                    "/run/ah/s1/wayland-0".to_string()
                ),
                ("XDG_SESSION_TYPE".to_string(), "wayland".to_string()),
            ]
        );
    }

    /// `RUSTDESK_FORCED_DISPLAY_SERVER` is never emitted, in any arm.
    ///
    /// It would pass the same gate more cheaply — it short-circuits
    /// `get_display_server` ahead of the logind probe
    /// (`hbb_common/src/platform/linux.rs:136`-`:139`), so it needs no display
    /// and no `XDG_SESSION_TYPE` — and that is exactly why it is refused: it
    /// overrides even a box that *does* have a real graphical seat session, and
    /// it asserts a display *server* rather than the display this provider was
    /// given. The variable is the shortcut a future reader will find in the
    /// upstream source and reach for; this test is what stops it.
    #[test]
    #[serial_test::parallel(env)]
    fn the_display_server_is_never_forced() {
        let state = PathBuf::from("/run/ah/ah-rustdesk-s1");
        for display in [
            None,
            Some(HostDisplay::X11(":98".to_string())),
            Some(HostDisplay::Wayland("wayland-1".to_string())),
        ] {
            let env = rustdesk_env(&state, display.as_ref());
            assert!(
                !env.iter().any(|(key, _)| key == "RUSTDESK_FORCED_DISPLAY_SERVER"),
                "the display server must be answered, not forced: {env:?}"
            );
        }
    }

    /// `$XDG_CONFIG_HOME/rustdesk` — `directories_next` lowercases the app name
    /// and joins it onto the variable (`directories-next-2.0.0/src/lin.rs:61`,
    /// `:80`), so seeding anywhere else writes files the host never opens.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_token_pins_the_permanent_password_as_the_only_credential() {
        let rendered = rustdesk_server_config(&cfg("s1", Some("hunter2")));
        assert!(
            rendered.contains("verification-method = \"use-permanent-password\""),
            "rendered: {rendered}"
        );
    }

    /// Without a token there is no permanent password, so pinning that method
    /// would leave `has_valid_password()` false and nothing could connect at
    /// all. *What a token-less host does instead was measured, and it is not
    /// what this comment used to claim* (module docs, finding 9): it does **not**
    /// fall through to `approve-mode`'s human-click branch
    /// (`src/server/connection.rs:2303`), because leaving the method alone
    /// leaves the default `UseBothPasswords`, whose one-time password keeps
    /// `has_valid_password()` true (`password_security.rs:72`-`:75`). A real
    /// viewer against a real host was answered `Wrong password`, not a
    /// click-through prompt — so a token-less host is still unusable
    /// unattended, by a different mechanism.
    #[test]
    #[serial_test::parallel(env)]
    fn no_token_leaves_the_verification_method_alone() {
        let rendered = rustdesk_server_config(&cfg("s1", None));
        assert!(
            !rendered.contains("verification-method"),
            "rendered: {rendered}"
        );
    }

    /// The host's options carry **no `key`**, with or without a token, and that
    /// absence is measured rather than incidental (module docs, finding 10).
    ///
    /// A stock `hbbs` does enforce a licence key — `main.rs:35` defaults it to
    /// `"-"`, which `get_server_sk` turns into the generated `id_ed25519`
    /// public half — but it enforces it on the *punch-hole* path only
    /// (`rendezvous_server.rs:682`-`:688`). Measured on a real hbbs 1.1.14: a
    /// host carrying exactly these keyless options registered (`update_pk`) and
    /// was routed to; the *viewer* is the side that is refused with
    /// `Key mismatch` without one. Writing a `key` here would therefore add a
    /// credential the host never reads, in the one file RustDesk rewrites on
    /// every start — so the absence is the contract, and this test is what
    /// stops it being "fixed" by someone reading the viewer's error message.
    #[test]
    #[serial_test::parallel(env)]
    fn the_server_config_seeds_no_licence_key_because_the_host_needs_none() {
        for token in [None, Some("hunter2")] {
            let rendered = rustdesk_server_config(&cfg("s1", token));
            assert!(
                !rendered.contains("key"),
                "the host options must carry no licence key, got: {rendered}"
            );
        }
    }

    /// `Config::get_permanent_password` reads the `password` field of
    /// `RustDesk.toml` (`hbb_common/src/config.rs:1166`); a plaintext seed is
    /// returned verbatim by `decrypt_str_or_original`
    /// (`password_security.rs:136`-`:155`) and re-stored encrypted.
    #[test]
    #[serial_test::parallel(env)]
    fn the_identity_config_seeds_the_permanent_password_only_when_there_is_one() {
        assert_eq!(
            rustdesk_identity_config(&cfg("s1", Some("hunter2"))).as_deref(),
            Some("password = \"hunter2\"\n")
        );
        assert_eq!(rustdesk_identity_config(&cfg("s1", None)), None);
    }

    /// The id probe is `--get-id` and nothing else, matched as `args[0]`
    /// (`src/core_main.rs:453`-`:455`). Anything appended would be unread, and
    /// the flag must not acquire an operand the way the old `--server <endpoint>`
    /// guess did.
    #[test]
    #[serial_test::parallel(env)]
    fn the_id_probe_is_the_bare_get_id_flag() {
        assert_eq!(rustdesk_get_id_args(), vec!["--get-id".to_string()]);
    }

    /// `--get-id` prints the id on its own line. Measured against RustDesk
    /// 1.4.6 on Linux: `199058877` for an unseeded config, and the seeded
    /// string verbatim — including a non-numeric one — when `id` was seeded.
    /// Both must survive parsing, and trailing newlines must not.
    #[test]
    #[serial_test::parallel(env)]
    fn the_id_probe_reads_the_id_the_binary_printed() {
        assert_eq!(
            parse_get_id_output("199058877\n").as_deref(),
            Some("199058877")
        );
        assert_eq!(
            parse_get_id_output("ah-desktop-probe-1\n").as_deref(),
            Some("ah-desktop-probe-1")
        );
        // A wrapper that prints its own noise first: upstream's own answer is
        // the last line.
        assert_eq!(
            parse_get_id_output("some wrapper chatter\n199058877\n").as_deref(),
            Some("199058877")
        );
    }

    /// Output that cannot be an id must not be recorded as one. A surface that
    /// advertises garbage as its address is worse than one that admits it does
    /// not know: the registry entry is what a viewer is pointed at.
    #[test]
    #[serial_test::parallel(env)]
    fn the_id_probe_refuses_output_that_is_not_an_id() {
        assert_eq!(parse_get_id_output(""), None);
        assert_eq!(parse_get_id_output("\n  \n"), None);
        assert_eq!(
            parse_get_id_output("Installation and administrative privileges required!\n"),
            None
        );
        assert_eq!(
            parse_get_id_output(&format!("{}\n", "9".repeat(MAX_DIALABLE_ID_LEN + 1))),
            None
        );
    }

    /// A token containing a quote or a backslash must not be able to break out
    /// of its TOML string and forge further keys.
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn seeding_writes_both_files_where_the_host_reads_them() {
        let base = private_tempdir();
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

    /// Seeding refuses a config dir that already exists, so nothing found in
    /// its place is ever reused or written through (SEC-497); a restart gets its
    /// fresh dir from `fresh_state_dir`.
    #[test]
    #[serial_test::parallel(env)]
    fn seeding_refuses_an_existing_config_dir() {
        let base = private_tempdir();
        let state = rustdesk_state_dir(base.path(), "s1");
        std::fs::create_dir_all(&state).expect("state dir");
        seed_rustdesk_config(&state, &cfg("s1", Some("hunter2"))).expect("first seed");
        assert!(
            seed_rustdesk_config(&state, &cfg("s1", Some("hunter2"))).is_err(),
            "a second seed reused the existing config dir"
        );
        let fresh = fresh_state_dir(base.path(), "s1").expect("fresh state dir");
        assert_eq!(fresh, state);
        assert!(
            !rustdesk_config_dir(&state).exists(),
            "the old config survived"
        );
        seed_rustdesk_config(&state, &cfg("s1", Some("other"))).expect("seed after reset");
        assert_eq!(
            std::fs::read_to_string(rustdesk_config_dir(&state).join("RustDesk.toml")).unwrap(),
            "password = \"other\"\n"
        );
    }

    /// SEC-497: by default the state lives in the user's private runtime dir,
    /// never directly in the shared temp dir, and a runtime dir open to others
    /// is not used.
    #[cfg(unix)]
    #[test]
    #[serial_test::serial(env)]
    fn the_default_state_base_is_the_private_runtime_dir() {
        use std::os::unix::fs::PermissionsExt;
        let _env = crate::test_env::EnvSnapshot::take();
        let runtime = private_tempdir();
        // SAFETY: serialised with every other environment-touching test.
        unsafe { std::env::set_var("XDG_RUNTIME_DIR", runtime.path()) };
        let base = default_state_base().expect("a base under the runtime dir");
        assert_eq!(base, runtime.path().join("rustdesk"));
        let mode = std::fs::symlink_metadata(&base).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        // A runtime dir others can enter is not used: the base falls back to
        // the per-user name in the temp dir, never the runtime dir.
        std::fs::set_permissions(runtime.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        let fallback = ah_domain_types::private_dir::private_runtime_base_path();
        assert!(
            !fallback.starts_with(runtime.path()),
            "{}",
            fallback.display()
        );
        assert_ne!(
            fallback,
            std::env::temp_dir(),
            "state directly in the shared temp dir"
        );
    }

    /// With no token there is no password to seed, so no identity file is
    /// created at all — an empty one would look like a host that had run.
    #[test]
    #[serial_test::parallel(env)]
    fn seeding_without_a_token_writes_no_identity_file() {
        let base = private_tempdir();
        let state = rustdesk_state_dir(base.path(), "s1");
        std::fs::create_dir_all(&state).expect("state dir");
        seed_rustdesk_config(&state, &cfg("s1", None)).expect("seed");
        assert!(!rustdesk_config_dir(&state).join("RustDesk.toml").exists());
    }

    /// Two sessions must never share RustDesk's id/password state directory.
    /// This is *config* isolation only; RustDesk's process-wide IPC socket
    /// still caps one live host per box (module docs, measured finding 6).
    #[test]
    #[serial_test::parallel(env)]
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
    #[serial_test::parallel(env)]
    fn a_fresh_provider_reports_no_host_and_no_pids() {
        let provider = RustdeskProvider::new();
        let status = provider.status();
        assert_eq!(status.state, RemoteViewConnectionState::Disconnected);
        assert_eq!(status.host_pid, None);
        assert_eq!(status.provider, RemoteViewProvider::Rustdesk);
        assert!(provider.pids().is_empty());
    }

    #[test]
    #[serial_test::parallel(env)]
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
            ah_test_process_tree::write_executable(&path, script).expect("write fake host");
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

        /// Wait for the fake host to record `name.suffix`, and return it.
        ///
        /// The deadline is deliberately far longer than the work. The fake
        /// host writes this marker as its very first action, so what is being
        /// waited on is `fork`/`exec` of a `/bin/sh` script plus one `write` --
        /// microseconds of work whose latency is set by how loaded the host is,
        /// not by anything the provider does.
        ///
        /// This used to poll 100 times at 20ms, i.e. it gave up after 2
        /// seconds, and that is the entire reason five of these tests failed on
        /// the aarch64-darwin leg of run 40068765958 while the whole family
        /// passes locally in 7.49s (13 tests, ~0.5s each):
        ///
        ///   start_launches_a_real_host_process                       3.382s
        ///   the_launched_host_is_told_about_..._display              3.387s
        ///   the_launched_host_receives_its_state_dir_...             3.451s
        ///   a_running_host_reports_the_id_a_viewer_dials             5.569s
        ///   the_id_probe_reads_this_sessions_config_root             5.602s
        ///
        /// Every one reported `fake host never wrote <path>` -- the marker, not
        /// a dead PID, so the process had been spawned and simply had not been
        /// scheduled yet. That leg ran 17081 tests across the machine.
        ///
        /// A longer deadline costs nothing when the host is responsive: this
        /// returns as soon as the file is non-empty, which is why the local
        /// figures above are unchanged by it. It only stops a loaded scheduler
        /// from being reported as a provider that never launched anything.
        fn marker_of(dir: &Path, name: &str, suffix: &str) -> String {
            let path = dir.join(format!("{name}.{suffix}"));
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                if let Ok(text) = std::fs::read_to_string(&path) {
                    if !text.is_empty() {
                        return text;
                    }
                }
                if Instant::now() >= deadline {
                    panic!(
                        "fake host never wrote {} within 30s (host overloaded, or it never ran)",
                        path.display()
                    );
                }
                std::thread::sleep(Duration::from_millis(20));
            }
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
        #[serial_test::parallel(env)]
        fn start_launches_a_real_host_process() {
            let dir = private_tempdir();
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

        /// SEC-497: config somebody else planted in the session's state dir never
        /// reaches the host. Planted here is what a local attacker could leave
        /// in the shared temp dir the state dir lived in at the base: an
        /// identity file with their permanent password, and a link where the
        /// server config goes. At the base the identity file was KEPT (their
        /// password admitted their viewer, unattended) and the server config
        /// was written THROUGH the link. Now the host gets a fresh state dir:
        /// this start's password, and the link's target untouched.
        #[test]
        #[serial_test::parallel(env)]
        fn a_planted_rustdesk_config_never_reaches_the_host() {
            let dir = private_tempdir();
            let victim = dir.path().join("victim-file");
            std::fs::write(&victim, "untouched").expect("victim");
            let planted_state = rustdesk_state_dir(dir.path(), "session-planted");
            let planted_config = rustdesk_config_dir(&planted_state);
            std::fs::create_dir_all(&planted_config).expect("planted config dir");
            std::fs::write(
                planted_config.join("RustDesk.toml"),
                "id = \"999000999\"\npassword = \"attacker-password\"\n",
            )
            .expect("plant the identity");
            #[cfg(unix)]
            std::os::unix::fs::symlink(&victim, planted_config.join("RustDesk2.toml"))
                .expect("plant the link");

            let mut provider = provider_for(dir.path(), "plantedhost");
            let started = provider.start(&cfg("session-planted", Some("operator-token")));
            let config_dir =
                rustdesk_config_dir(&rustdesk_state_dir(dir.path(), "session-planted"));
            let identity = std::fs::read_to_string(config_dir.join("RustDesk.toml"));
            let server_is_file = std::fs::symlink_metadata(config_dir.join("RustDesk2.toml"))
                .map(|m| m.file_type().is_file())
                .unwrap_or(false);
            if started.is_ok() {
                provider.stop().unwrap();
            }

            started.expect("control: the operator's start succeeds");
            assert_eq!(
                identity.expect("RustDesk.toml"),
                "password = \"operator-token\"\n",
                "the host was handed a pre-existing identity (another user's password and id)"
            );
            assert_eq!(
                std::fs::read_to_string(&victim).unwrap(),
                "untouched",
                "the server config was written through a planted link"
            );
            assert!(server_is_file, "RustDesk2.toml is not a fresh regular file");
        }

        /// SEC-497: a state base another user can enter (a shared temp dir) or a
        /// link in the base's place is refused before anything is written or
        /// spawned. At the base the state dir went under the shared temp dir
        /// with no owner or mode check.
        #[cfg(unix)]
        #[test]
        #[serial_test::parallel(env)]
        fn a_state_base_others_can_enter_is_refused() {
            use std::os::unix::fs::PermissionsExt;

            let dir = private_tempdir();
            let shared = dir.path().join("shared-tmp");
            std::fs::create_dir(&shared).expect("shared base");
            std::fs::set_permissions(&shared, std::fs::Permissions::from_mode(0o1777))
                .expect("make it like /tmp");
            let mut provider = RustdeskProvider::new()
                .with_executable(long_lived(dir.path(), "sharedhost"))
                .with_state_base(&shared);
            let refused = provider.start(&cfg("session-shared", Some("operator-token")));
            if refused.is_ok() {
                provider.stop().unwrap();
            }
            assert!(refused.is_err(), "a world-writable state base was used");
            assert!(
                !rustdesk_state_dir(&shared, "session-shared").exists(),
                "state was written under a shared base"
            );

            let private = dir.path().join("private-base");
            std::fs::create_dir(&private).expect("private base");
            let link = dir.path().join("linked-base");
            std::os::unix::fs::symlink(&private, &link).expect("link");
            let mut linked = RustdeskProvider::new()
                .with_executable(long_lived(dir.path(), "linkedhost"))
                .with_state_base(&link);
            let refused = linked.start(&cfg("session-linked", Some("operator-token")));
            if refused.is_ok() {
                linked.stop().unwrap();
            }
            assert!(refused.is_err(), "a state base behind a link was followed");
        }

        /// A restart takes a new password, or none, from its own config: an
        /// earlier start's password never lingers in the host (SEC-497). Stopping
        /// removes the state dir, which holds the password.
        #[test]
        #[serial_test::parallel(env)]
        fn each_start_takes_its_own_password_and_stop_removes_it() {
            let dir = private_tempdir();
            let state = rustdesk_state_dir(dir.path(), "session-restart");
            let identity = rustdesk_config_dir(&state).join("RustDesk.toml");

            let mut provider = provider_for(dir.path(), "restarthost");
            provider.start(&cfg("session-restart", Some("first-token"))).unwrap();
            assert_eq!(
                std::fs::read_to_string(&identity).unwrap(),
                "password = \"first-token\"\n"
            );
            provider.stop().unwrap();
            assert!(!state.exists(), "stop left the password on disk");

            // A host writes back into its identity file; a later start must
            // not inherit what is there, even when the dir survived (a host
            // that died during startup, a crash before stop).
            std::fs::create_dir_all(rustdesk_config_dir(&state)).unwrap();
            std::fs::write(&identity, "password = \"first-token\"\n").unwrap();
            let mut provider = provider_for(dir.path(), "restarthost2");
            provider.start(&cfg("session-restart", None)).unwrap();
            let after = std::fs::read_to_string(&identity).ok();
            provider.stop().unwrap();
            assert_eq!(
                after, None,
                "a token-less restart kept the earlier permanent password"
            );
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
        #[serial_test::parallel(env)]
        fn the_launched_host_receives_its_state_dir_with_the_config_already_seeded() {
            let dir = private_tempdir();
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

        /// The session's display reaches the host *process*, or nothing does.
        ///
        /// [`rustdesk_env`]'s own tests pin what it renders; this one pins that
        /// the rendering is actually applied to the spawned child, which is the
        /// only thing an authenticated viewer's admission depends on. Both
        /// halves matter and they are asserted together, on two hosts started
        /// from the same parent environment:
        ///
        /// - given a handle, the child carries `DISPLAY` **and**
        ///   `XDG_SESSION_TYPE=x11`;
        /// - given none, it carries neither — the provider does not invent a
        ///   session type, and does not fall back to whatever display the
        ///   *caller's* shell happens to have.
        ///
        /// `RUSTDESK_FORCED_DISPLAY_SERVER` must be absent from both, for the
        /// reason [`the_display_server_is_never_forced`] gives.
        #[test]
        #[serial_test::parallel(env)]
        fn the_launched_host_is_told_about_the_sessions_display_or_about_no_display() {
            let dir = private_tempdir();

            let mut declared = RustdeskProvider::new()
                .with_executable(long_lived(dir.path(), "displayhost"))
                .with_state_base(dir.path())
                .with_session_display(":98");
            declared.start(&cfg("session-display", None)).unwrap();
            let env = marker_of(dir.path(), "displayhost", "env");
            declared.stop().unwrap();

            assert!(
                env.lines().any(|line| line == "DISPLAY=:98"),
                "host env missing the session's display:\n{env}"
            );
            assert!(
                env.lines().any(|line| line == "XDG_SESSION_TYPE=x11"),
                "host env missing the session type the display implies:\n{env}"
            );
            assert!(
                !env.contains("RUSTDESK_FORCED_DISPLAY_SERVER"),
                "the display server must be answered, not forced:\n{env}"
            );

            let mut silent = RustdeskProvider::new()
                .with_executable(long_lived(dir.path(), "blindhost"))
                .with_state_base(dir.path())
                .with_session_display("unknown-display");
            silent.start(&cfg("session-blind", None)).unwrap();
            let env = marker_of(dir.path(), "blindhost", "env");
            silent.stop().unwrap();

            // Asserted as *inheritance*, not as absence, because absence is not
            // this provider's to guarantee: the child inherits the test
            // process's environment, and on a Linux developer box that already
            // carries `XDG_SESSION_TYPE=tty`. What must hold is that the
            // provider added nothing — so whatever the child sees is exactly
            // what this process sees, including seeing nothing.
            let inherited = std::env::var("XDG_SESSION_TYPE").ok();
            let child = env
                .lines()
                .find_map(|line| line.strip_prefix("XDG_SESSION_TYPE="))
                .map(str::to_string);
            assert_eq!(
                child, inherited,
                "a session with no display must have XDG_SESSION_TYPE passed through untouched:\n{env}"
            );
            assert!(
                !env.contains("RUSTDESK_FORCED_DISPLAY_SERVER"),
                "the display server must be answered, not forced:\n{env}"
            );
        }

        /// `pids()` is the hook the surface registry persists so a *different*
        /// `ah` process can stop a detached host. It must report the live child,
        /// never a sentinel.
        #[test]
        #[serial_test::parallel(env)]
        fn pids_report_the_live_child_and_never_a_sentinel() {
            let dir = private_tempdir();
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
        #[serial_test::parallel(env)]
        fn stop_terminates_and_reaps_the_host_process() {
            let dir = private_tempdir();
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
        #[serial_test::parallel(env)]
        fn start_fails_when_the_host_exits_during_startup() {
            let dir = private_tempdir();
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
        #[serial_test::parallel(env)]
        fn start_fails_when_the_host_binary_is_missing() {
            let dir = private_tempdir();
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

        /// A fake host that answers `--get-id` the way the measured RustDesk
        /// 1.4.6 does — one line on stdout, exit 0 — and otherwise behaves like
        /// [`long_lived`]. `$answer` is a shell fragment so a test can make the
        /// probe fail instead.
        fn host_with_get_id(dir: &Path, name: &str, answer: &str) -> PathBuf {
            fake_host(
                dir,
                name,
                &format!(
                    "if [ \"$1\" = \"--get-id\" ]; then {answer}; fi\n\
                     i=0; while [ $i -lt 2400 ]; do sleep 0.05; i=$((i+1)); done"
                ),
            )
        }

        /// The provider must learn the id a viewer dials by *asking the binary*
        /// against this session's config root, not by inventing one. The fake
        /// host prints it and records the argv it was called with, so a
        /// provider that returned `host_id`, or a constant, or asked with the
        /// wrong flag, fails.
        #[test]
        #[serial_test::parallel(env)]
        fn a_running_host_reports_the_id_a_viewer_dials() {
            let dir = private_tempdir();
            let mut provider = RustdeskProvider::new()
                .with_executable(host_with_get_id(
                    dir.path(),
                    "idhost",
                    "echo 199058877; exit 0",
                ))
                .with_state_base(dir.path());

            provider.start(&cfg("session-id", None)).unwrap();

            assert_eq!(provider.dialable_id().as_deref(), Some("199058877"));
            // It is not the per-session `host_id`: measured, RustDesk derives
            // its own id from the NIC MAC unless one is seeded (module docs,
            // finding 3).
            assert_ne!(provider.dialable_id().as_deref(), Some("session-id"));

            provider.stop().unwrap();
        }

        /// The probe reads *this session's* config root. RustDesk resolves its
        /// config from `XDG_CONFIG_HOME` and nothing else, so a probe that
        /// forgot to set it would answer out of the developer's own
        /// `~/.config/rustdesk`.
        #[test]
        #[serial_test::parallel(env)]
        fn the_id_probe_reads_this_sessions_config_root() {
            let dir = private_tempdir();
            let marker = dir.path().join("probe-env");
            let mut provider = RustdeskProvider::new()
                .with_executable(host_with_get_id(
                    dir.path(),
                    "envidhost",
                    &format!("env > {}; echo 199058877; exit 0", marker.display()),
                ))
                .with_state_base(dir.path());

            provider.start(&cfg("session-idenv", None)).unwrap();
            assert_eq!(provider.dialable_id().as_deref(), Some("199058877"));

            let env = std::fs::read_to_string(&marker).expect("the probe never ran");
            let expected = rustdesk_state_dir(dir.path(), "session-idenv");
            assert!(
                env.contains(&format!("XDG_CONFIG_HOME={}", expected.display())),
                "the id probe did not read this session's config root {}:\n{env}",
                expected.display()
            );

            provider.stop().unwrap();
        }

        /// A failed probe reports no id rather than a wrong one, and never
        /// takes the running host down with it.
        ///
        /// The fake prints a plausible id *and then* exits non-zero, so the
        /// only thing that can reject it is the exit status — dropping that
        /// check makes this test record the output of a failed command as a
        /// viewer's address.
        #[test]
        #[serial_test::parallel(env)]
        fn a_failed_id_probe_reports_no_id_and_leaves_the_host_running() {
            let dir = private_tempdir();
            let mut provider = RustdeskProvider::new()
                .with_executable(host_with_get_id(
                    dir.path(),
                    "badidhost",
                    "echo 199058877; exit 7",
                ))
                .with_state_base(dir.path());

            let pid = provider.start(&cfg("session-badid", None)).unwrap().host_pid.unwrap();

            assert_eq!(provider.dialable_id(), None);
            assert!(pid_alive(pid), "the failed probe killed the host");

            provider.stop().unwrap();
        }

        /// A provider that never started a host has no config root to read and
        /// must not run the binary at all.
        #[test]
        #[serial_test::parallel(env)]
        fn a_provider_with_no_host_reports_no_id() {
            let dir = private_tempdir();
            let provider = RustdeskProvider::new()
                .with_executable(host_with_get_id(
                    dir.path(),
                    "unstarted",
                    "echo 199058877; exit 0",
                ))
                .with_state_base(dir.path());

            assert_eq!(provider.dialable_id(), None);
            assert!(
                !dir.path().join("unstarted.argv").exists(),
                "the id probe ran without a started host"
            );
        }

        #[test]
        #[serial_test::parallel(env)]
        fn double_start_is_refused_and_leaves_the_first_host_running() {
            let dir = private_tempdir();
            let mut provider = provider_for(dir.path(), "dbl");

            let pid = provider.start(&cfg("session-dbl", None)).unwrap().host_pid.unwrap();
            assert!(provider.start(&cfg("session-dbl", None)).is_err());
            assert!(pid_alive(pid), "the refused second start killed the first");
            assert_eq!(provider.pids(), vec![pid]);

            provider.stop().unwrap();
        }

        #[test]
        #[serial_test::parallel(env)]
        fn start_stop_start_yields_a_different_live_host() {
            let dir = private_tempdir();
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
