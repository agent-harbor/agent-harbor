# google-workspace-docs — Agent Harbor Extension

The built-in Google Docs, Drive & Sheets connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Legal, Ops & Knowledge Connectors"). It gives a legal or ops agent the
files of a Drive folder, any Google Docs document as Markdown (suggested
edits inline, comment threads alongside) and Sheets ranges, so counterparty
contracts and ops tables can be filed in the workspace and compared with the
playbook.

## Contents

- `extension.toml` — the connector manifest: the `google-workspace` MCP
  server (`ah-mcp-connector google-workspace --mode read-only`), the
  `google-workspace-oauth` credential and the `[connector_policy]`.
- `skills/google-docs-intake.md` — how the agent ingests documents.

## Tool tiers

| Tier        | Tools                                                                       |
| ----------- | --------------------------------------------------------------------------- |
| Read-only   | folder listing, document as Markdown, comment threads, Sheets range values  |
| Write-gated | **none yet** (comment replies and suggestions wait on an operator decision) |
| Forbidden   | `gdrive.files.delete`, `gdrive.files.trash`, `gdrive.permissions.create`    |

The token is sent only to `www.googleapis.com` (Drive), `docs.googleapis.com`
and `sheets.googleapis.com`. Signatory names, contact details and tax ids
are shielded as `contract_signatory_pii`, `crm_contact_pii` and
`tax_id_ein_ssn`.

## Setup

```sh
ah credentials add --service google-workspace --credential google-workspace-oauth --kind oauth_subscription --client-id <ID>
ah claude --with google-workspace-docs "File the Acme MSA from the legal intake folder"
```

## Current limits

- Replying to comments and proposing suggestions are not offered: the
  catalog routes them to `legal.approve` only for legal folders, and how a
  target-dependent approval is routed is still to be decided, so the tools
  are in no tier and are refused.
- The Drive change notification on intake folders is not declared yet; list
  a folder from a session.
