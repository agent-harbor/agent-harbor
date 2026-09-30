# AH CLI: Organization Teams and Grants

[← Back to CLI Overview](README.md)

---

## Organization Management (`ah team`, `ah grants`)

Commands for managing commercial platform organizations, team memberships, and third-party BYOS (Bring-Your-Own-Storage) grants.

Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines invocation syntax, options, and terminal formatting. For role-based access control, tenant isolation, and cryptographic consent boundaries, see the authoritative domain specifications:

- [Platform-Commercial.md](../Platform-Commercial.md)
- [Organizational-Context.md](../Organizational-Context.md)

### ah team

```text
ah team <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS
  list                         List teams in the active organization
  members <TEAM>               List members and assigned roles of a team
  workspaces <TEAM>            List workspace ownership mappings for a team

OPTIONS
  --org <ORG_ID>               Target organization (defaults to active platform context)
  --json                       Output results in structured JSON format
```

### ah grants

```text
ah grants <SUBCOMMAND> [OPTIONS]

SUBCOMMANDS
  list                         List active third-party BYOS access grants on your account
  revoke <GRANT_ID>            Revoke a third-party grant, closing relay sockets immediately

OPTIONS
  --json                       Output grant details as JSON
  --force                      Skip interactive confirmation on revocation
```

BEHAVIOR:

- **Independent Revocation**: `ah grants revoke` immediately closes relay sockets and terminates in-flight tool calls without requiring cooperation from the third-party client.

---

[← Back to CLI Overview](README.md)
