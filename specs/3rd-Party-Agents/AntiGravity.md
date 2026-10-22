# Antigravity (GUI) — Integration Notes

## Overview

- Website: <https://antigravity.google.com>
- Version tested: 2.2.1
- Short description: Antigravity is an agentic GUI manager and desktop application powered by Gemini 3. It runs an Electron-based frontend shell and launches a local programmatic `language_server` backend that exposes a conversation-driver API.

### Task start-up commands

Canonical invocations for starting tasks with the Antigravity GUI launcher:

- Direct prompt:
  ```bash
  ah antigravity "Implement new auth module"
  ```
- Specifying model (pro, flash, flash_lite):
  ```bash
  ah antigravity --model pro "Refactor core loop"
  ```

For a managed task, Agent Harbor launches `agy` with `--new-project` and
`--add-dir <workspace>`. AntiGravity does not infer an active workspace from
the process working directory; omitting either flag leaves headless tools
unable to address task files. The task-scoped Gemini settings also set
`toolPermission` to `always-proceed`, because `agy --print` has no interactive
reader for an approval prompt.

AntiGravity rejects active workspace paths containing dot-prefixed components.
REST-provisioned worktrees therefore use the visible
`~/AgentHarborWorkspaces` cache by default. Deployments can override this with
the absolute, non-hidden `AH_ANTIGRAVITY_WORKSPACE_CACHE_HOME` path. This
override applies only to AntiGravity workspace provisioning and cleanup; other
agents retain the configured workspace provider cache. Explicit overrides must
have no dot-prefixed component anywhere. For the default cache, the resolved
home is the Agent Harbor isolation boundary, so the visibility check applies to
the application-owned `AgentHarborWorkspaces` suffix; hidden components in the
trusted home prefix do not make the workspace path invalid.

Scenario-driven file edits use AntiGravity's native `write_to_file` tool. The
proxy derives and confines the target to the absolute active workspace declared
by the live request, rather than trusting the source workspace that existed
before REST provisioning. A missing or invalid live workspace fails the edit
instead of falling back to a host command.

### Window Isolation and Project Routing

Antigravity operates as a single-instance Electron application. Multiple workspaces/branches cannot run as separate GUI instances due to Electron's singleton locks. Instead, Agent Harbor achieves isolation by scoping conversations to a dedicated project UUID:

- A per-branch JSON configuration is registered under `~/.gemini/config/projects/<project-uuid>.json`.
- The workspace directory is mapped inside `~/.gemini/projects.json`.
- Prompt delivery is routed specifically to the isolated project ID.

### Session continuation (conversation resume)

Surfaced conversations list historical turns in the side panel of the GUI. Standard TUI/CLI resume commands (`ah session prompt`) target the specific conversation UUID dynamically via the local HTTP `/_agentapi/` service.

The `agy` CLI resumes a conversation only by ID (`--conversation=<id>`), from its `conversations/<id>.db` store. Agent Harbor does not write that store, so a time-travel restore or a resumed dormant session cannot resume `agy`: the forker declares AntiGravity `stateless` and restores it by prompt replay, with a warning (see [Agent-Time-Travel.md](../Agent-Time-Travel.md), "Restarting the agent from a SessionMoment", and [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md), "Forks").

### Where are chat sessions stored?

Antigravity stores nothing under `~/.antigravity`. Both the GUI and the `agy`
CLI share the Gemini home:

- `~/.gemini/antigravity-cli/conversations/<id>.db` — SQLite trajectory store
  (authoritative; opaque protobuf payloads)
- `~/.gemini/antigravity-cli/brain/<id>/.system_generated/logs/transcript.jsonl`
  — plain-text transcript mirror, which is what Agent Harbor parses

See [AntiGravity Session File Format](../../docs/research/AntiGravity-Session-File-Format.md)
for the full derivation.

### How to run the agent with a set of MCP servers?

MCP configurations translate into the global `~/.gemini/config/mcp_config.json` file. The local language server automatically reads and registers them upon starting up.

### Credentials

> **Status:** ✓ Import from the OS keyring and both token files | ✓ Account
> projection into both token files | ⚠ Not yet verified against a live `agy`
> 1.4.x; see [Known limitations](#known-limitations)

Authentication is Google Account OAuth, performed in the Antigravity desktop
shell or by running `agy` once and signing in. There is no API-key environment
variable: the `agy` binary exposes no `AGY_API_KEY`.

#### Where `agy` keeps its login

> **Evidence basis.** This subsection is derived from static analysis of the
> `agy` 1.3.5 binary (symbol names, string constants and their call sites),
> not from a running 1.4.x. `strings` of the 1.4.2 binary shows the same
> storage types and functions, so 1.4.x is reported to share this storage code.
> It is to be confirmed on a host running 1.4.x; until then, treat the
> details below as the best available reading rather than as observed
> behaviour.

`agy` has two credential stacks, and each keeps its own copy of the login:

- the **CLI stack** (`auth.keyringAuth`, `auth.cliFileTokenStorage`);
- the **login / language-server stack** (`codeassistclient.compositeTokenStorage`
  over `KeyringTokenStorage` and a file token storage).

Both store the login in the same places:

1. **The OS keyring** (primary), through
   [zalando/go-keyring](https://github.com/zalando/go-keyring), with service
   `gemini` and account `antigravity`:
   - Linux: a [Secret Service](https://specifications.freedesktop.org/secret-service/latest/)
     item with attributes `service=gemini` and `username=antigravity`, holding
     the raw value;
   - macOS: a login-Keychain generic password with service `gemini` and account
     `antigravity`. go-keyring stores the value as `go-keyring-base64:<base64>`,
     or `go-keyring-encoded:<hex>` in older go-keyring releases, and strips the
     prefix when reading.
2. **Token files** (fallback), written only when the keyring cannot be used:
   - CLI stack: `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`.
     This is also the only place older `agy` releases kept the login, so it is
     called the _legacy_ file below.
   - Login stack: `$HOME/.gemini/jetski-standalone-oauth-token`. This stack
     ignores `GEMINI_DIR`.

Every location holds the same `StoredToken` JSON, which wraps a Go
[`oauth2.Token`](https://pkg.go.dev/golang.org/x/oauth2#Token):

```json
{
  "auth_method": "consumer",
  "token": {
    "access_token": "...",
    "token_type": "Bearer",
    "refresh_token": "...",
    "expiry": "2099-01-01T00:00:00Z"
  }
}
```

The observed `auth_method` values are `consumer` and `gcp`. The usable access
token is `token.access_token`, not a string-valued top-level `token`, and
`token.expiry` is RFC 3339.

**Read and save order.** Unless the stack runs file-only (below), it reads the
keyring first and saves a new or refreshed login to the keyring. When a keyring
operation fails, it touches its keyring-unavailable marker and uses its token
file instead.

**File-only triggers.** A stack skips the keyring entirely, for both reads and
saves, when either of these holds:

- **Its keyring-unavailable marker is fresh**: the file
  `antigravity-keyring-unavailable` has an mtime less than one hour old. Only
  the mtime matters. Each stack has its own marker:
  - CLI stack: `<GEMINI_DIR>/antigravity-cli/cache/antigravity-keyring-unavailable`;
  - login stack: `$HOME/.gemini/cache/antigravity-keyring-unavailable`.
- **An environment detector fires**: WSL, a container (`/.dockerenv`), an SSH
  session (`SSH_CONNECTION`, `SSH_CLIENT` or `SSH_TTY`), Android, or no D-Bus
  session bus (neither `DBUS_SESSION_BUS_ADDRESS` nor an existing
  `/run/user/<uid>/bus`).

`agy` has no setting or variable that disables the keyring. `GEMINI_DIR`
relocates the CLI stack's state directory; it does not relocate the login
stack's files, and the keyring is per login session, not per `HOME`.

#### `ah credentials import agy`

`ah credentials import agy [NAME]` (alias `antigravity`) resolves the host's
login in `agy`'s own order and takes the first usable candidate:

1. ✓ the OS keyring entry (service `gemini`, account `antigravity`), with the
   go-keyring prefixes decoded. On Linux the Secret Service lookup never
   unlocks a locked collection, never shows a prompt, and gives up after 3
   seconds. On macOS it runs `/usr/bin/security` by absolute path with a
   scrubbed environment;
2. ✓ the legacy file `<GEMINI_DIR or ~/.gemini>/antigravity-cli/antigravity-oauth-token`;
3. ✓ the jetski file `~/.gemini/jetski-standalone-oauth-token`.

Every candidate goes through the same validator: auth method `consumer` or
`gcp` and a non-empty `token.access_token`. A candidate that is missing,
unreadable, invalid or (for the keyring) unavailable is recorded and the next
one is tried, so a keyring failure never hides a usable file.

- ✓ Setting `AH_DISABLE_KEYCHAIN_FALLBACK` (to any value) disables every OS
  keyring read Agent Harbor makes, including this one. The import then looks
  at the two files only.
- ✓ When no candidate is usable, the error names every location in order with
  the reason it was not used, and never includes token content.
- ✓ `ah health` locates the login the same way but only checks that the keyring
  entry exists, without reading its secret, so macOS shows no Keychain access
  dialog. Files are read and validated as for the import.
- ✓ The login carries `token.refresh_token`, a Google OAuth refresh token.
  Google refresh tokens do not rotate: a refresh returns no new refresh token,
  and the token stays valid until it is revoked or unused for six months
  ([Google: Refresh token expiration](https://developers.google.com/identity/protocols/oauth2#expiration)),
  and agy logins are observed to stay valid for long periods across use. The
  imported account is therefore not recorded as `rotating-token`: it keeps an
  unrecorded kind, is sealed into the vault at import on a vault-enrolled
  device without the rotating-credential warning, and a plain
  `ah credentials push` uploads it (see
  [Credential-Minting-and-Sync.md](../Credential-Minting-and-Sync.md#sync-policy-by-credential-tier)).
  An agy account recorded `rotating-token` by an earlier release keeps that
  kind until it is removed and imported again.

#### Launching a stored account (`ah agy --account <name>`)

Agent Harbor launches `agy` with `HOME` set to the account's managed home and
`GEMINI_DIR=<home>/.gemini`. For an account launch:

- ✓ **Projection into both token files.** The stored login is written to
  `<home>/.gemini/antigravity-cli/antigravity-oauth-token` and to
  `<home>/.gemini/jetski-standalone-oauth-token`, so each stack finds it. A new
  file is created with mode 0600; an existing one is restricted to 0600 before
  it is rewritten. Every directory between the managed home and each file is
  restricted to 0700 first.
- ✓ **Keyring-unavailable markers.** Both stacks' markers in the managed home
  are created, or have their mtime set to now, so `agy` runs file-only: it
  neither reads the host user's keyring login ahead of the projected account
  nor saves the account's refreshed token into the host keyring. Failing to
  write a marker fails the launch. `DBUS_SESSION_BUS_ADDRESS` is left alone,
  because clearing it does not stop `agy` from finding `/run/user/<uid>/bus`
  and would break D-Bus users among the agent's commands.
- ✓ **Freshest-copy re-import.** When the account is next launched, the managed
  home's two token files are compared and the freshest usable copy is
  re-imported: the later `token.expiry`, then the later mtime, and the legacy
  file on a full tie. Unusable copies are skipped. A token rotated by either
  stack is therefore kept.
- ✓ Host token files are never imported into a stored account, because a
  `StoredToken` carries no account identity. They remain candidates only for a
  no-account remote launch.
- ✓ **Remote executors** receive the login under both token paths. Files that
  hold no usable login are skipped.

#### Known limitations

- ⚠ **The markers expire after one hour.** A session that runs longer may
  resume using the keyring. Its next refresh is then saved into the host
  keyring, and the rotated token is missing from the projected files that the
  next launch re-imports. The markers are touched when the launch
  configuration is built, not at spawn.
- ⚠ **Remote executors get no markers.** A remote `agy` whose environment has
  a working keyring is not kept off it.
- ⚠ **A marker can still be fresh for a later no-account launch** in the same
  managed home within the hour, which then also runs file-only.
- ⚠ **Not verified against a live `agy` 1.4.x.** The storage model above comes
  from static analysis of 1.3.5, and the integration tests use fixture tokens
  and a fake Secret Service.

These gaps are tracked in
[issues/2026-10-20-agy-account-launches-stay-off-the-os-keyring-only-for-an-hour-and-only-locally.org](../../issues/2026-10-20-agy-account-launches-stay-off-the-os-keyring-only-for-an-hour-and-only-locally.org).

#### Implementation

- [`crates/ah-agents/src/os_keyring.rs`](../../crates/ah-agents/src/os_keyring.rs):
  the read-only `KeyringReader` (macOS `security`, Linux Secret Service),
  `AH_DISABLE_KEYCHAIN_FALLBACK`, and `decode_go_keyring_value`.
- [`crates/ah-agents/src/antigravity.rs`](../../crates/ah-agents/src/antigravity.rs):
  `AgyCredentialResolver` (`resolve`, `locate`), `AGY_KEYRING_ENTRY`, the token
  file constants, and `mark_os_keyring_unavailable`.
- [`crates/ah-cli/src/credentials/commands.rs`](../../crates/ah-cli/src/credentials/commands.rs):
  `import_account` (classification and the seal at import).
- [`crates/ah-credentials/src/kind.rs`](../../crates/ah-credentials/src/kind.rs):
  `RefreshTokenSemantics::of`, the provider table that lists Google logins as
  reusable.
- [`crates/ah-cli/src/agent/start.rs`](../../crates/ah-cli/src/agent/start.rs):
  account projection, `freshest_agent_home_credentials`, and the remote
  credential files.

#### Key Integration Tests

- [`crates/ah-cli/tests/credentials_commands.rs`](../../crates/ah-cli/tests/credentials_commands.rs):
  `test_credentials_import_agy_reads_keyring_only_login` runs the real `ah`
  binary against a fake Secret Service on a private `dbus-daemon`; the
  legacy-file-only, jetski-only and no-login cases assert the imported account
  and the error that names every location.
- [`crates/ah-cli/tests/vault_sync_e2e.rs`](../../crates/ah-cli/tests/vault_sync_e2e.rs):
  `e2e_imported_google_logins_push_without_include_rotating` (an agy and a
  Gemini import are sealed and uploaded by a plain push),
  `e2e_imported_rotating_logins_stay_local_until_include_rotating` (Codex and
  `grok login` imports are held back) and
  `e2e_minted_long_lived_claude_token_syncs_without_include_rotating`.
- [`crates/ah-cli/src/agent/start_tests.rs`](../../crates/ah-cli/src/agent/start_tests.rs):
  `agy_account_projects_token_files_and_keeps_agy_off_the_os_keyring`,
  `agy_account_reimports_a_token_rotated_into_either_file` and
  `remote_agy_credential_files_cover_both_token_paths`.
