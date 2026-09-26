# AH CLI: Authentication and Platform Sessions

[← Back to CLI Overview](README.md)

---

## Authentication Commands (`ah login`, `ah logout`)

The authentication command group connects a machine to a central Agent Harbor control plane, manages developer credentials, and synchronizes fleet platform sessions. Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the command interface, terminal flows, exit codes, and flag precedence. For platform security, token vaults, and daemon sync mechanisms, see the authoritative domain specifications:

- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Executor-Enrollment.md](../Executor-Enrollment.md)

### ah login

```text
ah login [--server <NAME|URL>] [--device-name <NAME>] [--unlock <auto|password|os-keychain|tpm|passkey>] [--no-sync] [--browser | --device-code] [--passphrase-file <PATH>] [--json]

DESCRIPTION
  Connect this machine to a central Agent Harbor control plane — by default the
  hosted platform at `https://agent-harbor.com`, or any self-hosted `ah server` via
  `--server`. Authenticates to the platform, stores a local platform session, and
  prepares vault unlock/sync plumbing. It uses local-browser Authorization-Code + PKCE
  when available unless `--device-code` is specified; otherwise falls back to device flow.

OPTIONS
  --server <NAME|URL>          Target platform server URL or alias (default: configured remote-server or hosted platform)
  --device-name <NAME>         Human-readable name for this device in the fleet
  --unlock <METHOD>            Vault unlock method (auto|password|os-keychain|tpm|passkey)
  --no-sync                    Stop after authentication without enrolling local vault
  --browser                    Force browser-based Authorization Code + PKCE flow
  --device-code                Force OAuth2 device authorization code flow
  --passphrase-file <PATH>     Read vault unlock passphrase from file
  --json                       Emit machine-readable JSON session metadata
```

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
