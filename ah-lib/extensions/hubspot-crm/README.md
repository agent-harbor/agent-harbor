# hubspot-crm — Agent Harbor Extension

The built-in HubSpot CRM & Marketing connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Marketing, Growth & CRM Connectors"). It gives a marketing or sales agent
HubSpot contacts, companies, deals, pipelines with their stage funnels and
win cycle, and marketing email engagement, and lets it _propose_ deal stage
transitions, notes, tasks and sequence enrolments for human approval.

## Contents

- `extension.toml` — the connector manifest: the `hubspot` MCP server
  (`ah-mcp-connector hubspot --mode <access_mode>`), the `hubspot-oauth`
  credential and the `[connector_policy]` tool tiers.
- `skills/hubspot-pipeline.md` — how the agent ingests, analyses and
  proposes.

## Tool tiers

| Tier        | Tools                                                                                                                                            |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------ |
| Read-only   | contacts, companies, deals, pipelines, deal search by pipeline and stage, pipeline summary, marketing email statistics                           |
| Write-gated | deal stage update, note, task, sequence enrolment (all `publication.approve`)                                                                    |
| Forbidden   | `hubspot.contacts.delete`, `hubspot.contacts.batch_archive`, `hubspot.companies.delete`, `hubspot.deals.delete`, `hubspot.marketing_emails.send` |

The credential is sent only to `api.hubapi.com`. Contact fields are shielded
as `crm_contact_pii`.

## Setup

```sh
ah credentials add --service hubspot --credential hubspot-oauth --kind oauth_subscription --client-id <ID>
ah credentials add --service hubspot --credential hubspot-write-oauth --kind oauth_subscription --client-id <ID>
ah claude --with hubspot-crm "Summarise the sales pipeline's stage conversion"
```

## Current limits

- A launch with this connector is refused while its credential would reach
  the sandbox in cleartext (Department SaaS Connectors milestone M7d).
- `hubspot-write-oauth` carries the write scopes
  (`crm.objects.deals.write`, `crm.objects.contacts.write`,
  `automation.sequences.enrollments.write`) that only the server's executor
  of an approved proposal receives, never the session (M7e); the connector
  server does not perform an approved write yet (milestone M5).
- Marketing email drafts in the portal are not offered: whether a staging
  draft needs approval is still to be decided, so the tool is in no tier and
  is refused.
- The `X-HubSpot-Signature-v3` webhook trigger is not declared yet.
