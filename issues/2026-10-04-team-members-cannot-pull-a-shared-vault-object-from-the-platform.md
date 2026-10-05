# Team members cannot pull a shared vault object from the platform

|             |                                                                                                    |
| ----------- | -------------------------------------------------------------------------------------------------- |
| Status      | open                                                                                               |
| Recorded    | 2026-10-04                                                                                         |
| Observed in | agent-harbor @ 792599faf (platform @ ce82275), and unchanged by Hosted-Tenant-Isolation Batch 9    |
| Area        | platform `ah-vault-sync` object store; product `ah-vault-sync-client` pull; `ah credentials share` |

## Observed

A shared credential (`ah credentials share <account> --team <team>`) is a
`SharedObject` whose DEK is wrapped to the Team Key. The sync client pushes
it through `PUT /api/v1/vault/objects/{id}` with the writer's own bearer
token, and the platform stores it in the **writer's** vault: every object
statement in `ah-vault-sync` is keyed by the authenticated user (and, for an
organization token, the organization). The PUT's `team` field drives only the
advisory refresher check; the server does not store it.

A team member pulls with `GET /api/v1/vault/objects` and
`GET /api/v1/vault/objects/{id}` under the member's own token, which list and
read only the member's own objects. So no member other than the writer ever
receives the shared object from the platform. The end-to-end tests that pass
(`crates/ah-vault-sync-client/tests/shared_object_sync.rs`,
`crates/ah-cli/tests/shared_refresh_e2e.rs`) run against an in-process mock
store that keeps one object map for every caller, so they do not exercise
the per-user scoping of the real service.

Batch 9 keeps the per-user scoping and makes the database enforce it
(RESTRICTIVE owner policies on `vault_objects`), so the gap is now also a
database fact rather than only a handler's `WHERE` clause.

The read path is the only missing piece for an organization token. The
organization's team directory is readable by every active member, so a writer
can resolve the members' published keys and the advisory refresher check
works. For a token with no organization, Batch 9 also made the team
directory the publisher's own (before, every personal user read, and could
plant, every other personal user's entries for a team id), so team sharing
needs an organization token, which matches the spec's owner model (a shared
vault belongs to a team inside an organization).

## Expected

`specs/Platform-Login-and-Credential-Sync.md`, "Authorized refresher, shared
use": "Read for all: the secret's DEK is wrapped to the Team Key, so every
current member decrypts", and "sync propagates it to all members".

## Evidence

- `platform/crates/ah-vault-sync/src/store.rs`: `get_object`, `list_objects`
  select by `(org_id, user_id)` or `user_id`.
- `crates/ah-vault-sync-client/src/client.rs`: `pull` lists through
  `transport.list_objects()`, the caller's own list.
- `rest_server_vault_isolates_personal_and_org_vaults_through_the_served_router`
  (`crates/ah-rest-server/tests/hosted_boot_pg.rs`): user Y's `GET` of user
  X's object in their shared organization answers 404.

## Suggested direction

Store a shared object as a team-vault object: keyed by the organization and
the team, readable by every member of that team in the organization's
directory, writable only by the team's authorized refresher (the advisory
check becomes the write gate, the client signature stays authoritative). The
database posture would be the organization relation's tenant floor plus a
team-membership predicate; that needs a design decision on how team
membership is proven in the signed context (the directory is server-readable
metadata, not the admin-signed chain).

## Related

`specs/Hosted-Tenant-Isolation.md` ("The vault storage");
`milestones/Hosted-Tenant-Isolation.milestones.org` M2.
