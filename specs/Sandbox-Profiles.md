# Sandbox Profiles

## Implementation Status

- Status: Partial / In Progress (`🚧`)
- Local OS Isolation Profiles (Linux/macOS/Windows): `✓` ([`crates/ah-sandbox`](../crates/ah-sandbox), [`crates/sandbox-core`](../crates/sandbox-core), [`crates/ah-sandbox-macos`](../crates/ah-sandbox-macos), [`crates/ah-sandbox-windows`](../crates/ah-sandbox-windows))
- Named Sandbox Profile Config Schema: `✓` ([`crates/ah-config-types/src/server.rs`](../crates/ah-config-types/src/server.rs#L160))
- Third-Party Confinement Profile (`third_party_native_minimal_v1`): `🚧`
  - `SandboxConformanceArtifact` + signature verification: `✓` ([`crates/ah-sandbox/src/conformance.rs`](../crates/ah-sandbox/src/conformance.rs))
  - Grant-router gate (exact-match, fail-closed): `✓` ([`crates/ah-sandbox/src/grant_router.rs`](../crates/ah-sandbox/src/grant_router.rs))
  - **Linux** realization — user namespaces + `seccomp` + Landlock + a network namespace: `✓` ([`crates/sandbox-landlock/src/lib.rs`](../crates/sandbox-landlock/src/lib.rs), [`crates/sandbox-third-party-profile/src/lib.rs`](../crates/sandbox-third-party-profile/src/lib.rs)). Requires **Landlock ABI 4 or later**: below it `CONNECT_TCP` cannot be restricted, so brokered-egress-only is not enforceable and the profile refuses to establish rather than running with a weaker boundary.
  - **macOS** and **Windows** realizations: `🚧` — the _gate_ is implemented and tested for all three platforms, but no macOS Seatbelt profile and no Hyper-V/VM container is measured yet, so neither platform can produce a conformance artifact and native third-party routing is therefore disabled on both. That is the fail-closed behaviour the gate specifies, not a workaround for it.

Known gaps in the Linux realization, stated here rather than left to be discovered:

- **No PID namespace, and therefore no private `/proc`.** `CLONE_NEWPID` takes effect only
  for children created after the `unshare`, so a process that unshares it is not itself in
  the new namespace; obtaining one correctly needs a `clone`-then-`exec` that belongs to the
  launcher. `/proc` is consequently granted read-only, which lets a confined process read
  `/proc/<pid>/*` for processes **at its own uid**. Cross-uid `/proc` is still refused by the
  kernel.
- **The `seccomp` filter is a deny filter, not a default-deny allowlist.** It refuses the
  escape-relevant syscall surface (`ptrace`, `process_vm_readv`, `setns`, `mount`, `bpf`, the
  keyring calls, …) with a default of `ALLOW`. A true allowlist must enumerate every syscall
  a modern language runtime issues, and a missing entry is a `SIGSYS` in production rather
  than a refused operation. The filter is defence-in-depth _inside_ the boundary; the
  boundary itself is Landlock plus the network namespace, both of which are default-deny by
  construction.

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
  [Third-Party-Web-Integration.md → Host-execution confinement for third-party grants](../platform/specs/Third-Party-Web-Integration.md#host-execution-confinement-for-third-party-grants):
  - **No host home / user-profile mount** — `$HOME`, `~/.ssh`, `~/.aws`, keychains and
    other user profiles are not present in the sandbox filesystem view.
  - **Scratch-only filesystem** — fresh ephemeral writable scratch + read-only minimal
    runtime; no host-path passthrough except an explicitly consented, narrowly-scoped
    project mount.
  - **Brokered egress only** — no direct network; all outbound traffic goes through the
    credential broker/egress proxy allowlist; no local-network/link-local/loopback
    reachability. On Linux, the per-host slice of this design is already realized for
    third-party Extensions via a **DNS-informed dynamic egress allowlist** running inside the
    session network namespace: an in-netns filtering DNS resolver admits only the Extension's
    declared MCP hosts and populates an nftables deny-by-default `output` chain's dynamic
    timeout sets on each resolution (tracking CDN IP rotation) — the `toFQDN` / `dns+nft`
    pattern; see [Extensions.md](Extensions.md) §"Network egress for third-party Extensions" and EX8b
    in [Extensions milestones](../milestones/2026-09-25-Extensions.milestones.org). The full brokered-egress tier
    remains the transparent **SNI-inspecting proxy** in the netns, which closes the residual
    (DNS-based filtering does not verify the TLS SNI actually sent).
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

Conformance artifact format (`SandboxConformanceArtifact`):

The "versioned conformance artifact" above is a **signed, machine-readable**
object — JSON or its CBOR encoding — that the grant router consumes as the
gate for third-party native/local routing. It is not free-form prose; the
router matches on its fields exactly.

```jsonc
{
  "profile_name": "third_party_native_minimal_v1",
  "profile_version": "1.0.0",
  "os": "linux", // "linux" | "macos" | "windows"
  "kernel_build": "6.12.85-1-ah", // exact OS/kernel build the suite ran on
  "sandbox_impl_digest": "sha256:…", // digest of the profile implementation under test
  "test_suite_digest": "sha256:…", // digest of the conformance test suite that produced this result
  "result": "pass", // "pass" | "fail"
  "produced_at": "2026-07-01T00:00:00Z",
  "expires_at": "2026-10-01T00:00:00Z", // staleness horizon; router treats an expired artifact as absent
}
```

The object is signed by the build/CI signing key in the operator's trust
root (a detached signature or COSE_Sign1 for the CBOR encoding); the grant
router **verifies the signature before reading any field**.

That ordering is enforced structurally rather than by convention: the implementation's
`UnverifiedArtifact` holds the payload as opaque bytes and exposes **no accessor for any
field**, so the only way to reach `os` or `result` is through the verification step, which
returns a `VerifiedArtifact`. Reading a field before verifying the signature does not
typecheck.

**What the artifact does NOT say about itself.** The artifact carries a
`test_suite_digest` and nothing about what that suite demonstrates. The mapping from a
digest to its **isolation mechanism** and its **demonstrated denials** lives in the
operator's trust root (the "accepted-suite list"), not in the artifact — because a field
an artifact populates about its own coverage is a field whoever produced the artifact
chooses. The strongest thing a hostile or merely incompetent suite can do is name a digest
the operator has never accepted, which is a refusal.

The isolation mechanism is a **closed** set, and `windows-job-object-only` is a member of
it. That is deliberate: a job-object-only deployment occurs in the field, and leaving it
out of the set would make such a configuration arrive as "the record did not parse" rather
than as a refusal naming what is wrong with it. It is the one member for which
`is_structural_boundary()` is false, and the gate refuses it by name.

**Grant-router gate (exact-match, fail-closed).** Before routing a
third-party grant to native/local execution the router requires an artifact
that is **all** of:

1. **signature-valid** against the operator trust root;
2. **exact-match** on `(profile_name, profile_version, os, kernel_build)`
   for the host it is about to run on — a different kernel build, OS, or
   profile version does **not** satisfy the gate;
3. `result == "pass"`;
4. **non-expired** (`now < expires_at`) and non-stale relative to the
   configured maximum artifact age;
5. produced by a `test_suite_digest` on the operator's accepted-suite list
   and describing the `sandbox_impl_digest` actually deployed on that host.

If any condition fails — artifact absent, signature invalid, mismatched
OS/build/profile, `result == "fail"`, expired, or stale — native/local
routing for the third-party grant is **disabled on that platform**: the
grant falls back to a stronger executor or is refused, never silently
downgraded (matching the gate described above). A generic
`local`/`container`/`disabled` selection is accepted for a third-party grant
only when it aliases to a **passing, matching, non-stale**
`third_party_native_minimal_v1` artifact.

**Negative tests (required).** The conformance suite that emits a `pass`
MUST include negative cases that fail the build if the profile does **not**
block them: an attempt to read host `$HOME`/keychain, a `ptrace` of another
process, a direct (non-brokered) network egress, and a loopback/link-local
reach. A suite that cannot demonstrate these denials MUST emit
`result: "fail"`, and the router MUST NOT treat a `pass` artifact lacking
the negative-test coverage (per `test_suite_digest`) as acceptable.

Configuration:

- See [Configuration](Configuration.md) for `[[sandbox-profile]]` entries (name, type, and options) and selecting a profile via `--sandbox`/fleet or by name in config. For single-session local sandbox execution parameters, see [`[sandbox]` in Configuration](Configuration.md#sandbox-configuration).

Notes:

- Snapshot preference and workspace mounting are described in [FS-Snapshots/FS-Snapshots-Overview](FS-Snapshots/FS-Snapshots-Overview.md). In fleets, snapshots are taken on the leader host only.

---

## Implementation

- [`crates/ah-sandbox/src/conformance.rs`](../crates/ah-sandbox/src/conformance.rs): the `SandboxConformanceArtifact`, its Ed25519 detached signature over a domain-separated payload, and the closed `ConformanceOs` / `ConformanceResult` / `IsolationMechanism` / `DemonstratedDenial` domains.
- [`crates/ah-sandbox/src/grant_router.rs`](../crates/ah-sandbox/src/grant_router.rs): the fail-closed gate. `NativeRoutingWitness` has a private field and no public constructor, and `RoutingDecision` has no variant that runs natively without one — so "never silently downgraded" is the absence of a representation rather than a check.
- [`crates/sandbox-landlock/src/lib.rs`](../crates/sandbox-landlock/src/lib.rs): Landlock via the three raw syscalls, with the ABI negotiated from the kernel and every access mask masked down to what it supports.
- [`crates/sandbox-third-party-profile/src/lib.rs`](../crates/sandbox-third-party-profile/src/lib.rs): the Linux realization, composing a user namespace, a network namespace, a `seccomp` filter and a Landlock ruleset into one irreversible `establish` call. Its conformance probe ([`src/bin/conformance_probe.rs`](../crates/sandbox-third-party-profile/src/bin/conformance_probe.rs)) runs inside the confinement.
- [`crates/ah-sandbox`](../crates/ah-sandbox): Cross-platform path classification, policy builder, and provider traits.
- [`crates/sandbox-core`](../crates/sandbox-core): the native Linux sandbox (namespaces, mounts, cgroups, seccomp).
- [`crates/ah-sandbox-macos`](../crates/ah-sandbox-macos): macOS Seatbelt sandboxing profile provider.
- [`crates/ah-sandbox-windows`](../crates/ah-sandbox-windows): Windows AppContainer, Job Object, and token-based sandboxing.
- [`crates/ah-config-types/src/server.rs`](../crates/ah-config-types/src/server.rs): Strongly-typed `SandboxProfile` schema for fleet configuration.

## Key Integration Tests

- [`crates/sandbox-third-party-profile/tests/t_third_party_native_profile_conformance_linux.rs`](../crates/sandbox-third-party-profile/tests/t_third_party_native_profile_conformance_linux.rs): a real confined process attempts every denial in the minimum profile, each paired against an unconfined run of the identical sequence; the measured result is then signed into a real artifact and driven through the gate.
- [`crates/sandbox-third-party-profile/tests/t_host_exfil_redteam.rs`](../crates/sandbox-third-party-profile/tests/t_host_exfil_redteam.rs): the parent binds a listener on every egress class and counts received bytes, so "nothing escaped" is a measurement at the far end rather than a verdict at the near one.
- [`crates/ah-sandbox/tests/t_third_party_native_profile_conformance.rs`](../crates/ah-sandbox/tests/t_third_party_native_profile_conformance.rs): the macOS and Windows gate decisions, including the requirement that a job-object-only configuration fails the gate.
- [`crates/ah-cli/tests/sandbox_path_classes.rs`](../crates/ah-cli/tests/sandbox_path_classes.rs): Asserts cross-platform path classification rules across sandbox profiles.
- [`crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs`](../crates/ah-sandbox-windows-e2e-tests/tests/smoke_tests.rs): Tests Windows sandbox profile launch and isolation invariants.
