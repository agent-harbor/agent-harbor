# Agent Harbor Security Review Threat Model

<!-- cspell:words callees exploitability -->

Status: Draft for security-review campaigns.

This document is a working threat model for Agent Harbor security review
sessions. It is intentionally narrower than the general
[Security Model](Security-Model.md): it focuses on the review work around
login, local credentials, vault/team state, vault sync, review-agent workflow
integrity, and the VM/devcontainer environments used to run reviewers.

Related references:

- [Platform Login and Credential Sync](../specs/Public/Platform-Login-and-Credential-Sync.md)
- [Credentials Management](../specs/Public/Credentials-Management.md)
- [Credentials Integration Audit](../specs/Public/Credentials-Integration-Audit.md)
- [Project VM Recipes](../specs/Public/Project-VM-Recipes.md)
- [Devcontainer Design](../specs/Public/Nix-Devcontainer/Devcontainer-Design.md)
- [How to Confirm and Fix Security Issues](contributors/how-to-confirm-and-fix-security-issues.md)

## Security Objectives

Security review agents should evaluate Agent Harbor against these objectives:

1. User authentication cannot be confused across login modes, redirect targets,
   accounts, devices, tenants, or local machines.
2. Secrets are never written outside their intended store, leaked in logs,
   included in images, returned in error bodies, or exposed to unrelated agents.
3. Vault and team state are bound to the requested user, device, team, and
   object identity at every read, write, sync, materialization, and merge point.
4. Review agents follow the intended campaign process: threat model, confirm
   exploitability with an automated attack test, fix the enforcement boundary,
   verify, and leave mergeable work for the coordinator.
5. VM and devcontainer review environments faithfully expose the repository,
   platform submodule, daemon/session observability, filesystem snapshots, sudo
   requirements, and test surfaces needed to review the real product.

## Assets

- Platform access tokens, refresh tokens, device codes, PKCE verifiers, OAuth
  authorization codes, browser callback data, and local session metadata.
- Local credential registry files, encrypted credential payloads, account
  metadata, agent-specific credential homes, and provider tokens.
- Vault user keys, device public keys, wrapped keys, team key state, team
  membership metadata, encrypted objects, sync cursors, and audit metadata.
- Review-session records, prompts, status files, reports, tmux panes, isolated
  worktrees, patch commits, and coordinator merge decisions.
- VM/devcontainer images, project-layer recipe stages, bind mounts, host file
  injections, sudo rules, mounted submodules, caches, and daemon sockets.

## Trust Boundaries

- Browser to CLI loopback callback: localhost traffic, query parameters, state,
  PKCE verifier, and browser-rendered errors cross into trusted CLI state.
- Device-flow verification page to polling CLI: human approval and server-side
  state drive credential issuance to a headless process.
- CLI to local filesystem: account names, agent names, paths, symlinks, file
  modes, cache directories, and temporary files cross into credential storage.
- Local vault to platform vault-sync API: object IDs, object versions, team IDs,
  ciphertext, metadata, and HTTP error bodies cross process and network
  boundaries.
- Platform submodule to root repository: hosted-platform authorization fixes
  must be present inside VM/devcontainer workspaces, not only in the host clone.
- Review agent to coordinator: candidate findings become accepted only after
  automated evidence, focused verification, and coordinator merge.
- Host to VM/devcontainer: source trees, credentials, Docker/Podman sockets,
  SSH agents, caches, and sudo-dependent snapshot services cross isolation
  boundaries.

## Threat Actors

- Unauthenticated local attacker able to connect to loopback, race a callback,
  create files/symlinks in a shared workspace, or read permissive artifacts.
- Authenticated user attempting to access another account, tenant, team, device,
  credential, vault object, or platform billing/customer resource.
- Compromised or malicious platform service that can return malformed sync
  objects, misleading IDs, oversized errors, stale membership, or replayed state.
- Malicious project content or dependency script executed during VM/devcontainer
  provisioning, tests, hooks, or agent review.
- Malfunctioning or compromised review agent that reports unconfirmed findings,
  hides verification gaps, edits prompts to bypass process, or leaves unmerged
  fixes in isolated worktrees.

## Required Review Invariants

### Login, OAuth, and Device Flow

- PKCE browser login must bind authorization code, verifier, state, redirect
  URI, server URL, and account identity. A callback with mismatched state,
  callback path, host, port, or server binding must not create a session.
- Loopback callback handling must not reflect untrusted query values, OAuth
  errors, tokens, authorization codes, or provider response bodies into terminal
  output, logs, JSON reports, or browser pages.
- Device flow must bind the displayed user code to the requesting device,
  expiry, polling interval, server URL, and enrollment intent. Polling must
  handle pending, denied, expired, and rate-limited states without leaking raw
  server bodies.
- Logout and device revocation must clear or invalidate every local token and
  cached unlock capability that can authenticate the user after revocation.
- Review evidence should exercise both positive and negative flows: valid login,
  wrong state, unsafe redirect, denied device approval, expired device code, and
  redacted provider/server errors.

### Local Credential Storage

- Account and agent identifiers must be canonical before path construction.
  Dot segments, path separators, empty names, collisions after sanitization, and
  case-confusing aliases must not escape or alias `keys/<account>/<agent>.json`.
- Credential files and parent directories must be created with restrictive
  permissions. Existing symlinks, non-directories, world-writable ancestors, and
  races around final file creation must not redirect writes outside the
  credential store.
- Atomic writes must preserve confidentiality and integrity: temporary files use
  restrictive modes, are not reused by attackers, are flushed before rename, and
  do not leave readable plaintext or partial encrypted payloads behind.
- Agent credential propagation must use allowlisted environment variables,
  read-only mounts, forwarded sockets, or encrypted local state. Secrets must
  never be baked into devcontainer or VM image layers.
- Review evidence should include traversal, symlink, permission, collision,
  malformed metadata, and redaction tests.

### Vault and Team State

- Team IDs, member IDs, device IDs, and object IDs must be validated before they
  become filesystem paths, HTTP paths, map keys, cache keys, or audit labels.
  IDs with `/`, `..`, `.`, empty strings, control characters, or non-canonical
  sanitized aliases must be rejected or treated as absent before dereferencing.
- Reads must re-check that deserialized state belongs to the requested identity.
  If the path lookup for `team_id=A` returns state whose embedded ID is `B`, the
  result must be rejected rather than trusted.
- Membership and authorization must be revalidated at the point where vault
  material is read, shared, refreshed, synced, rotated, or returned. Cached team
  membership cannot be the only enforcement layer for a sensitive operation.
- Team removal, device revocation, key rotation, and replayed sync versions must
  not leave stale capabilities that decrypt or update future team state.
- Review evidence should prefer attack tests that attempt the forbidden read or
  write through the public API or command surface, then assert that no alternate
  path was created and no protected state was returned.

### Vault-Sync HTTP and Object IDs

- Object IDs must be canonical before URL construction. Dot segments, encoded
  slashes, duplicate encodings, empty IDs, and sanitized collisions must not let
  a client address a different remote resource than the one it authorized.
- HTTP clients must redact access tokens, refresh tokens, device codes,
  ciphertext bodies where sensitive, raw provider errors, sync server error
  bodies, and bearer headers from all returned errors and logs.
- Sync responses must bind object ID, owner/team, version, operation, and
  ciphertext metadata. A response for object `B` cannot satisfy a request for
  object `A`, even if the HTTP request succeeded.
- Retry, pagination, and conflict handling must not replay stale writes or
  accept server-selected object identity without client-side validation.
- Review evidence should include malformed object IDs, mismatched response IDs,
  oversized/redacted server errors, replay/conflict cases, and tenant/team
  boundary checks.

### Review-Agent Workflow Integrity

- A security review session is not complete because an agent reported a
  finding. It is complete only after the agent or coordinator has an automated
  attack test, a fix at the shared enforcement boundary, focused verification,
  and a mergeable commit or an explicit no-issue report.
- Review agents must not weaken assertions, disable tests, add environment-only
  skips, or replace real boundaries with mocks to make a security test pass.
- The coordinator must track isolated worktrees, reviewer status files, reports,
  process exits, cleanup tokens, and merge commits. Timed-out reviewers must not
  keep running invisibly or consume a job slot indefinitely.
- CLI and REST observability are part of the review contract. Active review
  sessions should appear in `ah session` CLI views and daemon REST/session
  surfaces with enough detail to inspect prompts, logs, timelines, status, and
  cleanup state.
- Review prompts should keep reviewers on the intended workflow: build a local
  threat model, inspect callers and callees, confirm exploitability, add
  focused package-scoped tests, avoid host-wide heavy suites, and leave fixes
  for the coordinator to merge.

### VM and Devcontainer Prerequisites

- Agent Harbor project VMs and devcontainers must contain the root repository,
  initialized submodules, and especially the `platform/` submodule when platform
  authentication, billing, tenant, or vault-sync behavior is in scope.
- The environment must run the same `ah` surfaces reviewers are testing:
  `ah review`, `ah session`, daemon REST/session APIs, agent launchers, and the
  package-specific test commands documented in `AGENTS.md`.
- Filesystem snapshot support must be explicit. If the FS snapshot daemon
  requires sudo, the VM/container recipe must provide a narrowly scoped sudoers
  rule or documented privileged startup path, and tests must fail clearly when
  the daemon/socket is missing rather than silently degrading the review.
- Runtime secrets and host credentials must be injected at run time through
  audited mounts, environment allowlists, or forwarded sockets. They must not be
  copied into image layers, recipe outputs, caches, reports, or starting-point
  artifacts.
- Bind mounts and caches must not let the guest overwrite host-controlled config
  unexpectedly. Host config mounts should be read-only unless the recipe
  explicitly needs write access and documents why.
- Reviewers should verify basic prerequisites before security work: sudo policy,
  FS snapshot daemon health, platform submodule availability, git identity,
  network access expected by the review, test command availability, and CLI/REST
  session observability.

## Review Evidence Checklist

For each confirmed issue, keep evidence that shows:

1. The violated invariant and the trust boundary involved.
2. The attacker-controlled input or stale capability.
3. The protected asset that would be read, written, synced, logged, or exposed.
4. The automated attack/regression test and the focused command that ran it.
5. The enforcement boundary changed by the fix.
6. Adjacent surfaces swept for the same class of bypass.
7. Remaining risk, if any, and whether the issue is blocked by environment,
   design, or implementation.

For a no-issue review, keep evidence that shows the threat model used, the
files and call paths inspected, the negative tests or existing regressions
consulted, and the verification performed.

## Open Review Questions

- Which server-side device-flow endpoints are production-ready versus specified
  but incomplete, and should current reviews treat missing device flow as a
  product gap or an implementation defect?
- Which ID formats are intended to be stable public protocol identifiers versus
  internal filesystem names? Reviewers should avoid accepting lossy
  sanitization unless the spec explicitly defines it as canonical.
- What exact sudoers policy should project VMs/devcontainers ship for the FS
  snapshot daemon, and how is that policy tested across Docker, Podman, Lima,
  and QEMU/KVM?
- Which CLI and REST session fields are required for external observability of
  review sessions, and which are best-effort diagnostic details?
- How should coordinator merge policy handle a reviewer that confirms and fixes
  an issue but times out during broad verification?
