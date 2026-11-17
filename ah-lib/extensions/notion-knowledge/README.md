# notion-knowledge — Agent Harbor Extension

The built-in Notion knowledge & database connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Legal, Ops & Knowledge Connectors"). It gives an ops agent the pages and
databases shared with a Notion integration (vendor registries, compliance
checklists, roadmaps) and mirrors pages into workspace Markdown, one way.

## Contents

- `extension.toml` — the connector manifest: the `notion` MCP server
  (`ah-mcp-connector notion --mode read-only`), the
  `notion-integration-token` credential and the `[connector_policy]`.
- `skills/notion-mirror.md` — how the agent mirrors pages and databases.

## Tool tiers

| Tier        | Tools                                                                         |
| ----------- | ----------------------------------------------------------------------------- |
| Read-only   | search, page properties, page mirrored to Markdown, database rows             |
| Write-gated | **none yet** (page updates and row mutations wait on their approval category) |
| Forbidden   | `notion.pages.archive`, `notion.blocks.delete`                                |

The token is sent only to `api.notion.com`. People properties are shielded
as `crm_contact_pii`.

## Setup

Create an internal integration in Notion, share the pages and databases it
may read with it, and seal its token:

```sh
ah credentials add --service notion --credential notion-integration-token --kind bearer_token --egress-host api.notion.com
ah claude --with notion-knowledge "Mirror the vendor registry into departments/ops"
```

## Current limits

- The mirror is one way: proposing page updates or row changes from the
  workspace is not offered until their approval category is decided.
- The `last_edited_time` cursor poll is not declared yet; query a database
  with `edited_after` from a session.
- A mirror reads at most 1000 blocks, four levels deep, and says when it
  stopped short.
