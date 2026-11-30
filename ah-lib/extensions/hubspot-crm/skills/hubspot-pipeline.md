---
name: hubspot-pipeline
description: Read HubSpot contacts, companies, deals, pipelines and marketing email engagement through the hubspot-crm connector, summarise the pipeline's funnel and win cycle, and propose deal stage changes, notes, tasks and sequence enrolments for approval. Use when a marketing or sales task needs CRM or campaign data.
---

# HubSpot pipeline and campaigns

This skill is the CRM step of the `marketing-operations` loop. The
connector's MCP server is `hubspot`; every call goes through the Connector
Tool Gateway.

## Acquire

| Need                                    | Tool                                                                    |
| --------------------------------------- | ----------------------------------------------------------------------- |
| Contacts, companies, deals              | `hubspot.contacts.list`, `hubspot.companies.list`, `hubspot.deals.list` |
| Pipelines and their stages              | `hubspot.pipelines.list`                                                |
| A pipeline's deals, optionally by stage | `hubspot.deals.search` (`pipeline_id`, `stage_id`)                      |
| Stage counts, amounts, funnel, cycle    | `hubspot.pipelines.summary` (`pipeline_id`)                             |
| Email engagement                        | `hubspot.marketing_emails.list`                                         |

Page with `after` (`page.next_after`) while `page.has_more` is true. A
pipeline summary covers at most 1000 deals and says `truncated` when it was
cut. A truncated summary is not the pipeline: compute the figures from the
pipeline's deals, paged through `hubspot.deals.search`, or report the summary
as covering 1000 deals of the pipeline's total and say so wherever it is used. Save each pull as JSON under `${options.artifact_inbox_dir}/` exactly as
returned, so every figure traces to its `source_id`. Contact details are
personal data: quote them only where the task needs them.

## Propose

Deal stage changes (`hubspot.deals.update_stage`), notes and tasks
(`hubspot.notes.create`, `hubspot.tasks.create`) and sequence enrolments
(`hubspot.sequences.enroll`) are **write-gated**: calling one returns
`proposal_queued` and a proposal under `departments/marketing/outbox/` for a
`publication.approve` approver. State in the proposal why the change is due
and cite the records it rests on. Never send a marketing email or delete a
record: those tools are refused. Creating a marketing email draft in the
portal is not offered yet; write the email in the workspace instead.
