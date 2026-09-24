# AH CLI: Credential Management

[← Back to CLI Overview](README.md)

---

## Credential Management (`ah credentials ...`)

Commands for inspecting, injecting, and syncing credentials stored in the local encrypted vault.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines terminal syntax, subcommands, and output formatting. For encryption schemes, vault key scaling, and secret masking rules, see the domain specifications:
- [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md)
- [Outbound-Secret-Shielding.md](../Outbound-Secret-Shielding.md)

### ah credentials list

```text
ah credentials list [OPTIONS]

DESCRIPTION
  List all configured credential identifiers, scopes, and expiration timestamps.
  Secret values are masked and never printed to stdout.

OPTIONS
  --scope <SCOPE>              Filter by scope (system, user, repo, session)
  --json                       Output credentials list as JSON
```

### ah credentials set

```text
ah credentials set <NAME> [OPTIONS]

DESCRIPTION
  Store or update a credential in the local encrypted vault. When run interactively,
  prompts securely on stderr to prevent secrets appearing in shell history.

OPTIONS
  --value <SECRET>             Secret value (recommended only for automated scripts)
  --scope <SCOPE>              Storage scope (user [default], repo, session)
  --expires-at <TIMESTAMP>     Optional expiration timestamp (RFC 3339)
```

### ah credentials delete

```text
ah credentials delete <NAME> [OPTIONS]

DESCRIPTION
  Delete a credential from the vault.

OPTIONS
  --scope <SCOPE>              Scope of the credential to remove (default: user)
  --force                      Skip confirmation prompt
```

### ah credentials sync

```text
ah credentials sync [OPTIONS]

DESCRIPTION
  Synchronize organization-scoped credentials from the remote platform server into
  the local vault under the monotonic policy floor.

OPTIONS
  --server <URL>               Remote server endpoint to sync from
  --dry-run                    Preview credential changes without updating the local vault
```

---

[← Back to CLI Overview](README.md)
