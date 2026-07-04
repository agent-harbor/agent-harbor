---
status: Early-Draft, Needs-Expansion
---

Sandbox profiles define how local executions are isolated. They are orthogonal to UI and to local/remote mode. The profile is resolved from config or flags and determines the executor that hosts the agent and its per‑task workspace.

See [Agent-Harbor-Sandboxing-Strategies](Sandboxing/Agent-Harbor-Sandboxing-Strategies.md) for cross‑platform requirements and design principles that apply to all sandboxing approaches.

Why sandboxes (threats and safety):

- Accidental breakage of the host (e.g., `rm -rf /`, package manager changes, daemon starts).
- Prompt‑injection induced exfiltration or persistence beyond the per‑task workspace.
- Network egress controls and secret hygiene (limit where credentials are visible and what endpoints are reachable).
- Determinism: immutable base layers with copy‑on‑write upper layers make runs reproducible and easy to clean up.

Baseline requirements:

- Per‑task workspace must be isolated from the real working tree (snapshot + CoW or equivalent).
- No writes outside the workspace; only approved read‑only mounts (e.g., credential stores) when needed.
- Non‑root execution whenever possible; explicit elevation required and audited when unavoidable.

Profile types (predefined):

- container: OCI container (Docker/Podman). Options include image, user/uid, mounts, network, seccomp/apparmor.
- vm: Lightweight Linux VM (Lima/Colima, Apple Virtualization.framework, WSL2/Hyper‑V). Options include image, resources, networking.
- local: Local process sandbox using OS namespaces and primitives (Linux: user namespaces, cgroups v2, seccomp with dynamic file access control). See [Local-Sandboxing-on-Linux](Sandboxing/Local-Sandboxing-on-Linux.md) for detailed Linux implementation. Cross-platform support via equivalent isolation primitives.
- firejail: Linux Firejail profile with caps/seccomp filters.
- disabled: Run directly on host (policy‑gated, for already isolated environments like dedicated VMs).

Named, versioned confinement profiles (enforceable, conformance‑gated):

- `third_party_native_minimal_v1`: the **only** profile a third-party BYOS grant may use
  for local/native execution. The generic `local`, `container`, and `disabled` profiles
  are **explicitly rejected** for third-party grants (they permit host-home mounts, ambient
  network, or ptrace and are therefore not a sufficient boundary for untrusted-site-driven
  prompts). This is a **named, versioned** profile with **exact per-OS implementations** and
  a **required conformance artifact**; it enforces the concrete minimum profile mandated by
  [Third-Party-Web-Integration.md → Host-execution confinement for third-party grants](../../platform/specs/Third-Party-Web-Integration.md#host-execution-confinement-for-third-party-grants):
  - **No host home / user-profile mount** — `$HOME`, `~/.ssh`, `~/.aws`, keychains and
    other user profiles are not present in the sandbox filesystem view.
  - **Scratch-only filesystem** — fresh ephemeral writable scratch + read-only minimal
    runtime; no host-path passthrough except an explicitly consented, narrowly-scoped
    project mount.
  - **Brokered egress only** — no direct network; all outbound traffic goes through the
    credential broker/egress proxy allowlist; no local-network/link-local/loopback
    reachability.
  - **No inherited credentials or ambient authority**; **no cross-process reach** — no
    `ptrace`, no shared PID/IPC/mount namespace with host or broker, no host clipboard,
    keychain/keyring, ssh-agent socket, or host D-Bus.
  - **Per-OS realization (pinned by the conformance artifact):** Linux = user namespaces +
    `seccomp` allowlist + **Landlock** filesystem rules + a network namespace with
    brokered-egress-only routing (or a microVM/gVisor); macOS = App Sandbox / a maintained
    `sandbox-exec` profile with the above denials (or a VM where the OS version's profile is
    insufficient); Windows = a **VM or container with an actual fs/network sandbox** (job
    objects alone are **insufficient** and MUST NOT be presented as the isolation boundary).
  - **Conformance artifact + grant-router gate.** Each supported OS/build ships a
    **versioned conformance artifact** (the profile + a test that proves it drops host-fs,
    local-network, and non-brokered syscalls, and blocks ptrace/host-home/keychain). The
    **grant router requires a matching, non-stale artifact** for the exact OS/build/profile
    before routing a third-party grant to native/local execution; if the artifact is absent
    or failing, **native/local routing for third-party grants is disabled on that platform**
    (the grant falls back to a stronger executor or is refused — never silently downgraded).
    A generic `local`/`container`/`disabled` selection for a third-party grant is rejected
    unless it is aliased to a **passing** `third_party_native_minimal_v1` conformance
    artifact.

Configuration:

- See [Configuration](Configuration.md) for `[[sandbox]]` entries (name, type, and options) and selecting a profile via `--sandbox`/fleet or by name in config.

Notes:

- Snapshot preference and workspace mounting are described in [FS-Snapshots/FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md). In fleets, snapshots are taken on the leader host only.
