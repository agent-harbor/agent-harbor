---
title: Login Surface Lifecycle — Heartbeat & Idle Reaping
status: Draft
last_updated: 2026-10-07
related:
  - Interactive-Login-Requests.md
  - Hard-Credential-Enrollment-and-Transfer.md
  - Credential-Automation.md
---

# Login Surface Lifecycle — Heartbeat & Idle Reaping

Interactive login surfaces (a nested headless Sway + wayvnc + noVNC + real
Chromium, one per `LoginRequest`) are **resources** and must get the no-leaks
treatment: spawned on demand, kept alive while a viewer is actually watching,
and reaped a grace period after the viewer stops — never leaked when a tab is
closed or a request is withdrawn.

## Problem with the prior model

The surface lifetime was tied **only** to the `LoginRequest` status (alive while
`pending`), with no viewer signal:

- **Abandoned-tab leak:** closing the viewer tab without pressing Cancel left the
  request `pending`, so the surface (Chromium + Sway + wayvnc) lived forever.
- **Withdraw leak:** `withdraw` removed the registry entry and killed the
  registered host PIDs, but never signalled the `ah desktop login-session`
  process — its Chromium/Sway lingered.
- No resource bound: idle surfaces accumulated (one real Chromium each).

`viewerCount` existed on `RemoteViewStatus` but was never wired to real
connections or to lifetime.

## Model

A surface is **demand-driven and heartbeat-kept**:

1. **Spawn on demand.** Creating a `pending` login request auto-provisions the
   surface (existing `AH_LOGIN_AUTO_PROVISION` path). An initial heartbeat is
   stamped at spawn.
2. **Heartbeat.** While the WebUI surface panel is mounted it POSTs
   `/api/v1/login-requests/{id}/surface/heartbeat` every ~10 s. Each heartbeat
   stamps `last_seen = now` in a request-scoped sidecar
   (`{registry}/login-heartbeat-{id}`), owner-checked against the request.
3. **Respawn on view.** If a heartbeat arrives for a `pending` request whose
   surface is no longer live (reaped while idle, or died), the heartbeat
   re-provisions it. A spawn and the request's terminal transition are
   serialized per request: the spawn holds the request's surface lock, which
   `complete` / `withdraw` / `expire` also take before their reap, and it
   re-reads the request under that lock, so no surface is started for a request
   that is no longer `pending`. A respawned surface is a fresh browser on the
   same profile: the provider session and cookies the profile kept carry over,
   while a challenge that was half-way through in the reaped window starts
   again, and the surface panel says so.
4. **Idle reap.** A daemon background sweep (every ~15 s) reaps any surface whose
   `now − last_seen > grace` (default **90 s**, `AH_LOGIN_SURFACE_IDLE_GRACE_MS`)
   by stopping the login-session's process tree (Unix: SIGINT → its own clean
   teardown, SIGKILL backstop, registered host PIDs killed; Windows: its Job
   Object terminated — see Mechanism), and removing the entry + sidecars.
   The `LoginRequest` stays durable; the surface respawns on the next heartbeat.
5. **Immediate reap on terminal.** `complete` / `withdraw` / `expire` reap the
   surface right away (fixes the withdraw leak).

The grace window (90 s ≫ 10 s heartbeat) absorbs reloads, brief network blips,
and the resume-on-refresh gap without tearing the surface down.

## Mechanism

- **Process-tree teardown.** The daemon owns the login-session as a whole
  process tree, through each platform's containment primitive
  (`crates/ah-rest-server/src/handlers/login/surface_process.rs`); its PID is
  recorded at `{registry}/login-pid-{id}` on every platform.
  - **Unix — process group.** The login-session is spawned in its own process
    group (`setsid`), so the recorded PID is also its PGID. Reaping sends SIGINT
    to it (triggering its existing Ctrl-C teardown, which removes the registry
    entry and kills its host group), then after a short grace SIGKILLs the group
    as a backstop; registered host PIDs from the entry are killed too. A
    recorded PID is not by itself the process: every recorded PID
    (the login-session's and each registered host PID) is stored with that
    process's start time and the host's boot id. A PID counts as the
    surface's, for the liveness probe and for every signal to it or to its
    group, only while the process running under it has the recorded start
    time on the same boot. So a reap works from the sidecar alone, even after
    a daemon restart, and a PID the system has given to another process is
    treated as a dead surface: its sidecars are removed and nothing is
    signalled. While the daemon that spawned the login-session runs, it holds
    a handle that cannot be recycled (a pidfd on Linux) and signals through
    it.
  - **Windows — Job Object.** The login-session is started suspended inside a
    private, anonymous, kill-on-close Job Object
    (`ah_proc_contain::windows::WindowsCommandJob`) and resumed only once
    assigned, so every descendant it starts is a Job member. The daemon keeps
    the Job in memory, keyed by request id. Reaping terminates the Job (the
    whole tree, host processes included) and waits until every member has
    exited. Liveness is read from the retained root process object, not from
    the recyclable PID. Because the Job is kill-on-close, a daemon exit stops
    the surface tree rather than orphaning it; the next heartbeat finds it not
    alive and respawns it. There is no graceful phase: the login-session runs
    console-less, so a console Ctrl-C event cannot reach it. This costs nothing
    while `ah desktop login-session` is Linux-only; a Windows login-session
    needs a graceful-stop channel first (agent-harbor-pm
    `issues/2026-10-07-windows-login-surface-reap-has-no-graceful-stop-phase.md`).
- **Sidecars** (daemon-owned, alongside the surface registry):
  - `login-heartbeat-{id}` — `last_seen` epoch-ms (viewer liveness).
  - `login-pid-{id}` — the login-session PID with its start time and the boot
    id (on Unix also its PGID, the reap handle; on Windows diagnostic only — the
    reap handle is the in-memory Job).
- **Reaper** mirrors the existing sweeper pattern
  (`spawn_auto_approval_reaper`): a `tokio::interval` task spawned at daemon
  start, with a single-tick `run_login_surface_reap_sweep` seam for tests.

## API

`POST /api/v1/login-requests/{id}/surface/heartbeat`

- Owner-checked, by the request-owner predicate of
  [Interactive-Login-Requests.md § Per-request ownership and lifetime](Interactive-Login-Requests.md#per-request-ownership-and-lifetime)
  (the same check as the `/novnc/{id}/` proxy).
- Stamps `last_seen`; re-provisions the surface if the request is `pending` and
  no live surface exists.
- `204 No Content` on success; `404` if the request is unknown to the caller;
  `409`/no-op if the request is already terminal.

rest-client: `heartbeatLoginSurface(requestId)`. The WebUI surface panel pings it
on a ~10 s interval while mounted and stops on close/unmount.

## Milestone slices

- **L1** — sidecars + heartbeat endpoint + rest-client + panel heartbeat ping.
- **L2** — idle reaper (sweep + grace) + setsid/pid-record + reap-on-terminal.
- **L3** — respawn-on-heartbeat for a reaped-but-still-pending request.
- **L4** (follow-up) — wire real `viewerCount` from noVNC proxy connect/disconnect;
  spawn strictly on first view rather than on create.
