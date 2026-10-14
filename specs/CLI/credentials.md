# AH CLI: Credential Management

[← Back to CLI Overview](README.md)

---

## Credential Management (`ah credentials ...`)

Commands for managing agent credentials, encrypted vault accounts, cryptographic unlock methods, and platform credential synchronization.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal syntax, subcommands, and output formatting. For encryption schemes, vault key scaling, and secret masking rules, see the domain specifications:

- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Outbound-Secret-Shielding.md](../Outbound-Secret-Shielding.md)

```text
ah credentials [--json] [--compact] <SUBCOMMAND>

DESCRIPTION
  Manage credential accounts (registry, acquisition, encryption). Honors layered config;
  stores under `credentials.storage-path` (or resolved platform config dir/AH_HOME).

GLOBAL OPTIONS
  --json                        Emit machine-readable JSON for any subcommand output.
  --compact                     Use dense human output (affects list/encrypt-status).
```

### ah credentials add / import

```text
ah credentials add <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]
ah credentials import <codex|claude|cursor|gemini|grok> [NAME] [--encrypted] [--passphrase <P>]

DESCRIPTION
  Launch agent-specific acquisition in an isolated temp HOME, extract credentials, write
  registry entry, and mark status active/expired based on extraction metadata.

OPTIONS
  --encrypted                   Store the new account encrypted at rest.
  --passphrase <P>              Passphrase to use when `--encrypted` is set (prompts if omitted).

EXAMPLES
  ah credentials add codex "work-codex"
  XAI_API_KEY=xai-... ah credentials add grok "metered-xai"
  ah credentials add cursor --encrypted --passphrase "s3cr3t"
  ah credentials import claude work-claude
  ah credentials import grok work-grok
```

### ah credentials list

```text
ah credentials list [OPTIONS]

DESCRIPTION
  Display accounts grouped by agent with status indicators; secret values are masked
  and never printed to stdout. JSON output includes `name`, `agent`, `aliases`,
  `encrypted`, `status`, `created`, `last_used`.

OPTIONS
  --scope <SCOPE>               Filter by scope (system, user, repo, session)
  --compact                     Use compact single-line format
  --json                        Output credentials list as JSON
```

### ah credentials set

```text
ah credentials set <NAME> [OPTIONS]

DESCRIPTION
  Store or update a credential in the local encrypted vault. When run interactively,
  prompts securely on stderr to prevent secrets appearing in shell history.

OPTIONS
  --value <SECRET>              Secret value (recommended only for automated scripts)
  --scope <SCOPE>               Storage scope (user [default], repo, session)
  --expires-at <TIMESTAMP>      Optional expiration timestamp (RFC 3339)
```

### ah credentials remove / delete

```text
ah credentials remove <ACCOUNT> [--json]
ah credentials delete <NAME> [OPTIONS]

DESCRIPTION
  Remove an account or vault credential and delete both plaintext and encrypted files.
  Errors on unknown accounts.

OPTIONS
  --scope <SCOPE>               Scope of the credential to remove (default: user)
  --force                       Skip confirmation prompt
  --json                        Output JSON confirmation
```

### ah credentials verify

```text
ah credentials verify <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]

DESCRIPTION
  Decrypts if needed and validates the stored credential payload. On success updates
  `last_used` and sets status to `active`.
```

### ah credentials reauth / refresh

```text
ah credentials reauth <ACCOUNT> [--passphrase <P>] [--method <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--json]
ah credentials refresh <ACCOUNT> [--mode <native|web>] [--browser-profile <PROFILE>] [--timeout-seconds <SECONDS>] [--passphrase <P>] [--vault-passphrase <P>] [--remote --executor <ID>] [--executor-url <URL>]

DESCRIPTION
  Re-run acquisition for an existing account, replacing stored credentials and refreshing
  `last_used`/status. `--method native` runs the agent's normal login flow; `--method web`
  routes browser-based subscription login through an Agent Harbor browser profile.

OPTIONS
  --passphrase <P>              Passphrase for encrypted accounts.
  --method <native|web>         Re-authentication workflow (default: native).
  --browser-profile <PROFILE>   Agent Browser Profile for `--method web` (default: default).
  --timeout-seconds <SECONDS>   Login timeout in seconds (default: 1800).

EXAMPLES
  ah credentials reauth codex-work --method web --browser-profile work-chatgpt
  ah credentials reauth gemini-personal --method web --timeout-seconds 2400
  ah credentials refresh codex-work --mode web --browser-profile work-chatgpt
```

### ah credentials encrypt / decrypt / encrypt-status

```text
ah credentials encrypt <ACCOUNT> [--passphrase <P>] [--json]
ah credentials decrypt <ACCOUNT> [--passphrase <P>] [--json]
ah credentials encrypt-status [ACCOUNT] [--json] [--compact]

DESCRIPTION
  `encrypt` converts a plaintext account to AES-256-GCM using Argon2id-derived key
  (tunables from `credentials.crypto`). Removes the plaintext file after writing encrypted payload.
  `decrypt` decrypts an encrypted account back to plaintext and removes the encrypted file.
  `encrypt-status` reports encryption state (`encrypted`/`plaintext`) for all accounts or a specific one.
```

### ah credentials device

```text
ah credentials device list
ah credentials device rename <DEVICE_ID> <NAME>
ah credentials device revoke <DEVICE_ID> [--passphrase <P>]

DESCRIPTION
  Manage enrolled vault devices. `revoke` removes the device's wrapped UMK and rotates
  the UMK, requiring a passphrase.
```

### ah credentials unlock-method

```text
ah credentials unlock-method show
ah credentials unlock-method set <auto|password|os-keychain|tpm|passkey> [--passphrase <P>]
ah credentials unlock-method rotate <os-keychain|tpm|passkey> [--passphrase <P>]

DESCRIPTION
  Inspect or change the vault unlock methods. Multiple backends may be co-enrolled so
  any one can unlock the UMK.

  Enrolling or rotating a backend adds a new wrapping of the UMK, so it always
  requires the passphrase (flag → AH_VAULT_PASSPHRASE → prompt).

  `os-keychain` uses the macOS Keychain or the Windows Credential Manager, which
  every build links. On Linux it uses the Secret Service and requires a build with
  the `vault-os-keychain` Cargo feature.
```

### ah credentials unlock / lock

```text
ah credentials unlock [--method <auto|password|os-keychain|tpm|passkey>] [--passphrase <P>] [--remember <DURATION>]
ah credentials lock

DESCRIPTION
  Unlock or lock the local vault session.

VAULT UNLOCK ORDER
  Every command that opens the vault for ordinary use (`unlock --method auto`,
  `sync`/`pull`/`push`, `share`, service credentials, refresh, sealing after
  `mint`/`add`/`import`, launching agents with vault-backed Extras, and the
  daemon's background sync) unlocks it the same way:

  1. `--passphrase` / `--vault-passphrase`, else a non-empty AH_VAULT_PASSPHRASE.
     A wrong passphrase is an error; the keystore is not tried instead.
  2. The OS keystore, when `os-keychain` is enrolled and the preferred method is
     not `password` (`unlock-method set password` keeps the enrollment but turns
     this step off). No prompt.
  3. An interactive passphrase prompt. Without a passphrase on stdin the command
     fails with "no vault passphrase provided". Commands that can proceed
     with a locked vault (push-only sync, sealing after a store) prompt only on
     a terminal, and the daemon never prompts.

  If the keystore step fails (entry missing, access denied), the command falls
  back to step 3 and, when that fails too, reports both causes.

  Commands that create a new way to decrypt the vault or re-wrap the UMK (`init`,
  `unlock-method set|rotate`, `recovery export|rotate|org-escrow-enable`,
  `device revoke`) and the passphrase-encrypted 2FA factor store (`2fa add-*`)
  always require the passphrase.
```

### ah credentials recovery

```text
ah credentials recovery export [--passphrase <P>]
ah credentials recovery rotate [--passphrase <P>]
ah credentials recovery shard --threshold <K> --of <N> --custodian <LABEL=HEX_PUBLIC_KEY>... [--recovery-key <KEY>]
ah credentials recovery org-escrow-enable --org-id <ID> --org-public <HEX_PUBLIC_KEY> [--passphrase <P>]
ah credentials recovery org-escrow-disable
ah credentials recovery status

DESCRIPTION
  Manage zero-knowledge recovery paths: Emergency Kit export/rotation, Shamir shards,
  and opt-in organizational escrow.
```

### ah credentials share / unshare

```text
ah credentials share <ACCOUNT> --team <TEAM> [--refresher <MEMBER>] [--server <SERVER>] [--passphrase <P>]
ah credentials unshare <ACCOUNT> --team <TEAM>

DESCRIPTION
  Share credentials with teams under authorized-refresher provenance.
```

### ah credentials sync

```text
ah credentials sync [OPTIONS]

DESCRIPTION
  Synchronize organization-scoped credentials and vault objects with the platform server
  under the monotonic policy floor.

OPTIONS
  --server <URL>               Remote server endpoint to sync from
  --push                       Push local changes to remote
  --pull                       Pull remote changes to local
  --status                     Show sync status without transferring
  --dry-run                    Preview credential changes without updating the local vault
  --passphrase <P>             Passphrase for vault decryption/encryption
```

### Operational Notes

- Passphrases may be supplied via `--passphrase` or will be prompted from stdin.
- Storage precedence: `credentials.storage-path` > `AH_HOME/credentials` > platform config dir; owner-only permissions enforced where supported.
- Temp acquisition directories are cleaned automatically; stale temp dirs older than 24h are pruned opportunistically.

---

[← Back to CLI Overview](README.md)
