# AH CLI: Authentication and Platform Sessions

[← Back to CLI Overview](README.md)

---

## Planned Changes

☐ Planned. Operator decision of 2026-11-04: `ah enroll` is retired and folded
into `ah login`, so one command connects a machine to a server, whether a
person signs in or an operator enrolls a host unattended. Plan:
[2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org](../../milestones/2026-10-22-Login-First-Onboarding-and-Vault-Sync.milestones.org).

Nothing `ah enroll` does is lost:

| `ah enroll` today ([server.md § ah enroll](server.md#ah-enroll))                        | Planned                                                                                                                                            |
| --------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `ah enroll install --bootstrap-token[-file]` (unattended, `ah executors mint-token`)    | `ah login --bootstrap-token[-file] <TOKEN>`                                                                                                        |
| `--identity-provider spiffe\|files\|vault\|exec` and its socket and certificate options | the same options on `ah login`                                                                                                                     |
| `--fleet-url`                                                                           | `ah login --fleet-url`                                                                                                                             |
| `--unless-enrolled` (idempotent re-runs; the NixOS `enrollments` option)                | `ah login --unless-enrolled`                                                                                                                       |
| promoting an automatic enrollment to an operator one                                    | `ah login --bootstrap-token[-file]` against a hub that has the automatic one promotes it, as `install` does                                        |
| `ah enroll list`, `status` (with why a row is disconnected)                             | `ah login list`, `ah login status`                                                                                                                 |
| `ah enroll pause`, `resume`, `set-default`, `reload`, `share --team`                    | `ah login pause`, `resume`, `set-default`, `reload`, `share --team`                                                                                |
| `ah enroll uninstall` (wipes the identity)                                              | `ah logout --enrollment <NAME>` (removes that operator enrollment and wipes its identity; plain `ah logout` keeps removing only the automatic one) |
| `ah enroll daemon enable\|disable\|status\|restart\|set`                                | `ah login service enable\|disable\|status\|restart\|set`                                                                                           |
| the `ah-enroll-admin` Unix group                                                        | unchanged: it gates the operator forms of `ah login`                                                                                               |

The names in the right-hand column are this spec's proposal; the decision is
that every capability moves to `ah login`.

`ah login --server <NAME|URL>` and `ah logout --server` become `--hub`, as on
every command ([Fleet-Observability.md](../Fleet-Observability.md)
FOBS-AREQ16).

The semantics stay [Executor-Enrollment.md](../Executor-Enrollment.md)'s
(§ 2.3, § 2.4). `ah login status` also reports each enrollment's dialed
address, connection attempt and identity expiry
([Fleet-Observability.md](../Fleet-Observability.md) § 4.2). The NixOS
`ah-enrollment-daemon` module moves to `ah login` in the same change.

## Authentication Commands (`ah login`, `ah logout`)

The authentication command group connects a machine to a central Agent Harbor control plane, manages developer credentials, and synchronizes fleet platform sessions. Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the command interface, terminal flows, exit codes, and flag precedence. For platform security, token vaults, and daemon sync mechanisms, see the authoritative domain specifications:

- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Executor-Enrollment.md](../Executor-Enrollment.md)

### ah login

```text
ah login [--server <NAME|URL>] [--device-name <NAME>] [--unlock <auto|password|os-keychain|tpm|passkey>] [--no-sync] [--browser | --device-code] [--api-key-file <PATH>] [--passphrase-file <PATH>] [--json]

DESCRIPTION
  Connect this machine to a central Agent Harbor control plane — by default the
  hosted platform at `https://agent-harbor.com`, or any self-hosted `ah server` via
  `--server`. Authenticates to the platform, stores a local platform session, and
  prepares vault unlock/sync plumbing. For the hosted platform the CLI auto-selects
  its OAuth acquisition mode — local-browser Authorization-Code + PKCE when a usable
  browser and a TTY are present, the device-authorization grant otherwise — which
  `--browser`/`--device-code` force. For an OSS single-user (`api_key`) server it
  exchanges the API key for a session instead (see "OSS single-user servers" below).
  The adaptive default is stated normatively in
  [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md).

OPTIONS
  --server <NAME|URL>          Target platform server URL or alias (default: configured remote-server or hosted platform)
  --device-name <NAME>         Human-readable name for this device in the fleet
  --unlock <METHOD>            Vault unlock method (auto|password|os-keychain|tpm|passkey)
  --no-sync                    Stop after authentication without enrolling local vault
  --browser                    Force browser-based Authorization Code + PKCE flow
  --device-code                Force OAuth2 device authorization code flow
  --api-key-file <PATH>        Log in to an OSS single-user server by exchanging the API key in this file
  --passphrase-file <PATH>     Read vault unlock passphrase from file
  --json                       Emit machine-readable JSON session metadata
```

#### OSS single-user servers (API-key login)

The OSS edition of `ah server` (SQLite, API-key authentication) does not serve
the hosted platform's browser/device OAuth endpoints. When `--server` resolves to
a `[servers.<name>]` catalog entry whose `auth_mode = "api_key"` (with an
`api_key_file`, preferred, or an inline `api_key`), `ah login` exchanges that key
for a platform-shaped session at `POST /api/v1/auth/api-key/session` rather than
running a browser or device flow (Self-Hosted-Fleet.md §3.1). The access + refresh
token pair is stored in the session store exactly like an OAuth session, and the
daemon then self-enrolls this machine as usual (Executor-Enrollment.md §2.4). The
session's subject is the deployment's fixed owner id; a key the server attributes
to a specific user (its per-user key table) yields that user's session instead, so
the exchange never grants more than the key itself could. **The API key itself is
never written to the session store.** A wrong or missing key fails the login with
a clear `401`, and the server offers the exchange only when it runs single-user
with a session signing key (JWT secret) configured.

Without a catalog entry, `ah login --server <URL> --api-key-file <PATH>` logs in by
URL and offers to save the server with `ah servers add`. Refreshing a stored OSS
session uses `POST /api/v1/auth/token` with `grant_type=refresh_token`.

**Using the stored session.** Every REST-backed command addressed with
`--server <NAME|URL>` (`ah agent start`, the `ah session` commands, `ah session
attach`, `ah executors mint-token`, `ah servers proxy`) resolves the server exactly as `ah login`
does and presents the session stored for it, else the catalog entry's API key
(Self-Hosted-Fleet.md §3.5). The session store records how each session was
obtained (`kind`: `oss_api_key` or `platform`), and that decides how it is
renewed: an access token past its expiry is renewed before the command's first
request, and one the server refuses with `401` is renewed and the request
retried once — an OSS session through the `refresh_token` grant, a platform
session through `POST /api/v1/auth/refresh`. The new pair replaces the old one
atomically, so a session command keeps working past the one-hour access token
without re-running `ah login`. When the server refuses the refresh (the
refresh token expired, or its API key was removed or replaced on the server),
the command fails with a message that says to run
`ah login --server <NAME|URL>`.

**What logging in gets you:**

- **Automatic Fleet Enrollment:** The per-user server daemon notices the new platform session and enrolls the host as an owner-scoped executor for as long as it runs (see [Executor-Enrollment.md §2.4](../Executor-Enrollment.md#24-automatic-enrollment--the-default-path-for-a-users-own-machine)). `ah login` signals the running server daemon so this takes effect immediately, or spawns one if none is running.
- **Fleet-Wide WebUI Control:** Every signed-in machine appears in the dashboard; tasks started from the WebUI can run on whichever machine can fulfill them.
- **Remote Attach from Any Terminal:** `ah session attach` works seamlessly across machines once mediated by an Agent Harbor server.
- **Fleet-Wide Tray Indicator:** The menu-bar/tray status switches from local sessions to "agents running anywhere in my fleet".
- **Credential Synchronization:** Vault secrets and organization credentials sync according to policy.

`--no-sync` stops after authentication (no vault enrollment). It does **not** disable fleet enrollment; use `ah enroll pause <name>` for that, or stay signed out. If the tenant's policy does not grant `executor.self_enroll`, login succeeds and reports that this machine cannot join the fleet.

Signing in is optional. Every Agent Harbor feature that does not inherently require a remote machine works fully signed out.

### ah logout

```text
ah logout [--server <NAME|URL>] [--forget-device] [--wipe] [--all] [--json]

DESCRIPTION
  Revoke the local platform session and lock the local vault. Tears down the automatic
  enrollment for that server and wipes its identity material, so the machine leaves
  the fleet. Operator-installed enrollments (`ah enroll install`) on the same host
  are untouched.

OPTIONS
  --server <NAME|URL>          Target server to log out from (default: active server)
  --forget-device              De-enroll and unregister the device from the platform
  --wipe                       Delete local synced ciphertext objects
  --all                        Attempt best-effort remote sign-out across all servers
  --json                       Emit machine-readable JSON status
```

---

[← Back to CLI Overview](README.md)
