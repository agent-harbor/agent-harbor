# Vault rows outlive the deletion of their user or organization

|             |                                                                                                 |
| ----------- | ----------------------------------------------------------------------------------------------- |
| Status      | open                                                                                            |
| Recorded    | 2026-10-04                                                                                      |
| Observed in | agent-harbor @ 792599faf (platform @ ce82275), and unchanged by Hosted-Tenant-Isolation Batch 9 |
| Area        | vault relations (`vault_*`, `user_vault_*`); platform organization deletion                     |

## Observed

- **User deletion.** On PostgreSQL only `vault_team_members` and
  `user_vault_team_members` carry a foreign key to `users`
  (`ON DELETE CASCADE`). `vault_devices`, `vault_objects`, `user_vault_devices`
  and `user_vault_objects` carry none (the PostgreSQL genesis never had one; the
  SQLite genesis does), so a deleted user's wrapped UMKs, device keys and
  ciphertext stay in the database.
- **Organization deletion.** The platform's deletion saga
  (`platform/crates/ah-platform-api/src/org_deletion.rs`, `purge_tenant`)
  deletes the organization's memberships and invitations and soft-deletes
  the organization. It does not touch `vault_devices`, `vault_objects` or
  `vault_team_members`, so the organization vault's rows stay too.

No principal can reach those rows afterwards (the request role holds no
DELETE on any vault relation, and the membership guard refuses every token of
a deleted organization), so this is retention, not exposure.

## Expected

`specs/Platform-Login-and-Credential-Sync.md`, "Device revocation": "the
platform drops that device's wrapped UMK and public keys"; and the platform
organization-deletion saga purges an organization's data apart from the
retained evidence categories (`RETAINED_CATEGORIES`), which do not include
the vault.

## Evidence

`\d vault_devices` on a converged database lists no foreign key;
`RETAINED_CATEGORIES` and `purge_tenant` in `org_deletion.rs` name no vault
relation.

## Suggested direction

Give the purge step a signed per-organization delete of the organization
vault's rows (it needs a narrowly granted DELETE, or a SECURITY DEFINER like
`org_resource_ledger_clear`), and add the missing `users` foreign keys (with
a migration that first removes orphaned rows), or a user-deletion step that
clears the personal vault.

## Related

`specs/Hosted-Tenant-Isolation.md` ("User-scoped relations", "The vault
storage"); `milestones/Hosted-Tenant-Isolation.milestones.org` M2.
