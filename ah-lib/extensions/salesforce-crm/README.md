# salesforce-crm — Agent Harbor Extension

The built-in Salesforce Sales Cloud connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Marketing, Growth & CRM Connectors"). It gives an agent bounded SOQL reads
of accounts, opportunities, contacts and tasks and a pipeline hygiene audit,
and lets it _propose_ opportunity stage and next-step updates and call-prep
notes for human approval.

## Contents

- `extension.toml` — the connector manifest: the `salesforce` MCP server
  (`ah-mcp-connector salesforce --mode <access_mode>`), the `sf-oauth`
  credential and the `[connector_policy]` tool tiers.
- `skills/salesforce-pipeline.md` — how the agent queries, audits and
  proposes.

## Tool tiers

| Tier        | Tools                                                                                                           |
| ----------- | --------------------------------------------------------------------------------------------------------------- |
| Read-only   | `salesforce.soql.query` (structured, at most 2000 rows), `salesforce.pipeline.hygiene`                          |
| Write-gated | `salesforce.opportunities.update_stage`, `salesforce.notes.create` (both `publication.approve`)                 |
| Forbidden   | `salesforce.records.delete`, `salesforce.records.mass_update`, `salesforce.soql.raw`, `salesforce.apex.execute` |

The agent never sends SOQL text: a query names an object, fields and
filters, and the connector builds it with escaped values and a row cap.

## Setup

```sh
ah credentials add --service salesforce --credential sf-oauth --kind oauth_subscription --client-id <ID>
```

## Current limits

- **The connector cannot reach Salesforce yet.** Salesforce serves each org
  from its own My Domain host, and declaring a per-tenant host in a connector
  manifest is pending approval. Until then every call is a tool error that
  sends nothing; only `login.salesforce.com` is declared.
- A launch is refused while its credential would reach the sandbox in
  cleartext (milestone M7d); an approved proposal sends nothing either, for
  the same reason.
- The CDC polling trigger on `OpportunityChangeEvent` is not declared yet.
