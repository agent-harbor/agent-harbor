# notion-knowledge — Agent Harbor Extension

The built-in Notion knowledge & database connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Legal, Ops & Knowledge Connectors"). It gives an ops agent the pages and
databases shared with a Notion integration (vendor registries, compliance
checklists, roadmaps), mirrors pages into workspace Markdown, and proposes
page property updates and new database rows that a person approves.

## Contents

- `extension.toml` — the connector manifest: the `notion` MCP server
  (`ah-mcp-connector notion --mode ${options.access_mode}`, default
  `write-gated`), the session's read-only `notion-integration-token`, the
  executor's `notion-write-token` and the `[connector_policy]`.
- `skills/notion-mirror.md` — how the agent mirrors pages and databases, and
  how a write proposal is held and decided.

## Tool tiers

| Tier        | Tools                                                                                           |
| ----------- | ----------------------------------------------------------------------------------------------- |
| Read-only   | search, page properties, page mirrored to Markdown, database rows                               |
| Write-gated | `notion.pages.update`, `notion.databases.create_row` (`knowledge.write`, `publication.approve`) |
| Forbidden   | `notion.pages.archive`, `notion.blocks.delete`                                                  |

A write is held as a proposal under `departments/ops/outbox/` and runs only
once a `publication.approve` approver approves it. `:access_mode=read-only`
lists the read tools only. The tokens are sent only to `api.notion.com`.
People properties are shielded as `crm_contact_pii`.

## Setup

Create two internal integrations in Notion. The session's integration gets
the "Read content" capability only, and is shared with the pages and
databases it may read. The executor's integration gets "Update content" and
"Insert content", and is shared with the pages and databases an approved
write may change. Seal each token:

```sh
ah credentials add --service notion --credential notion-integration-token --kind bearer_token --egress-host api.notion.com
ah credentials add --service notion --credential notion-write-token --kind bearer_token --egress-host api.notion.com
ah claude --with notion-knowledge "Mirror the vendor registry into departments/ops"
```

Only the server's executor of an approved proposal receives
`notion-write-token`, never the session.

## Current limits

- A launch path that cannot broker the credential refuses this connector
  (operator decision C); local and REST task launches broker it.
- Writes set page properties and add database rows only. A page's content
  (its blocks) is not offered as a write, and a database with more than one
  data source refuses a new row under Notion API version 2022-06-28.
- `ah credentials` has no Notion sign-in: both tokens are sealed by hand.
- The `last_edited_time` cursor poll is not declared yet; query a database
  with `edited_after` from a session.
- A mirror reads at most 1000 blocks, four levels deep, and says when it
  stopped short.
