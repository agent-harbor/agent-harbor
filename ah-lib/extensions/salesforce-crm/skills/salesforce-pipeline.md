---
name: salesforce-pipeline
description: Query Salesforce accounts, opportunities, contacts and tasks with bounded structured SOQL through the salesforce-crm connector, audit pipeline hygiene, and propose opportunity stage updates and call-prep notes for approval. Use when a sales or marketing task needs Salesforce data.
---

# Salesforce pipeline

This skill is the Salesforce step of the `marketing-operations` loop. The
connector's MCP server is `salesforce`; every call goes through the
Connector Tool Gateway.

## Query

`salesforce.soql.query` takes a structured query, never SOQL text:

```json
{
  "object": "Opportunity",
  "fields": ["Name", "StageName", "Amount", "CloseDate", "Account.Name"],
  "where": [
    { "field": "IsClosed", "op": "=", "value": false },
    { "field": "CloseDate", "op": "<", "date": "2026-12-31" }
  ],
  "order_by": "CloseDate",
  "limit": 200
}
```

`object` is `Account`, `Opportunity`, `Contact` or `Task`; filters are
AND-ed; `IN` and `NOT IN` take `values`; dates take `date` or `datetime`.
At most 2000 rows come back. `salesforce.pipeline.hygiene` (`as_of`,
`stale_days`) lists open opportunities whose close date passed, whose
activity is stale, or that lack a next step or an amount.

Save results as JSON under `${options.artifact_inbox_dir}/` exactly as
returned, with the `soql` the connector ran.

## Propose

Stage and next-step updates (`salesforce.opportunities.update_stage`) and
call-prep notes (`salesforce.notes.create`) are **write-gated**: calling one
returns `proposal_queued` and a proposal under `departments/marketing/outbox/`
for a `publication.approve` approver. Cite the records and findings each
proposal rests on.

Until the per-tenant host is configurable the connector answers every call
with an error saying nothing was sent; report that rather than retrying.
