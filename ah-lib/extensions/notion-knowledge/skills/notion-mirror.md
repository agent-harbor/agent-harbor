---
name: notion-mirror
description: Mirror Notion pages and databases (vendor registries, compliance checklists, roadmaps) into workspace Markdown through the notion-knowledge connector, and propose page property updates and new database rows for approval. Use when an ops or legal task needs knowledge kept in Notion, or a committed workspace spec should change it.
---

# Notion mirror

The connector's MCP server is `notion`; every call goes through the
Connector Tool Gateway. Reads run at once and read only what the
integration was shared. Writes never run in your session: each one is held
as a proposal that a person decides.

## Acquire

| Need                                      | Tool                                         |
| ----------------------------------------- | -------------------------------------------- |
| Find a page or database by title          | `notion.search` (`object`: page or database) |
| One page's properties                     | `notion.pages.get`                           |
| One page as Markdown                      | `notion.pages.markdown`                      |
| A database's rows, or those changed since | `notion.databases.query` (`edited_after`)    |

Property values come back flattened (a select as its name, a date as
`{start, end}`, people as names and emails). Page through results with
`start_cursor` from `page.next_cursor`.

## File

Save each mirrored page as Markdown under `${options.artifact_inbox_dir}/`
and each database as JSON rows beside it, with the page or database id and
the newest `last_edited_at` among the rows saved. Write that checkpoint only
once every row up to it is saved. The next mirror asks for rows with
`edited_after` that instant, which includes rows edited at it, and skips a
row whose id and `last_edited_at` it already holds. A page or row that can
no longer be read, or that a full mirror no longer lists (deleted, archived
or no longer shared with the integration), is marked withdrawn at the top of
its file rather than left looking current. If `blocks_truncated` is true, say so
in the file.

## Propose

Changes flow from committed workspace specs to Notion, and only through a
person's approval:

| Change                          | Tool                          |
| ------------------------------- | ----------------------------- |
| Set property values of one page | `notion.pages.update`         |
| Add one row to a database       | `notion.databases.create_row` |

Both take `properties`: property names (or ids) mapped to Notion property
value objects of API version 2022-06-28, each with exactly one key naming
its type, for example
`{"Status": {"status": {"name": "Under review"}}, "Renewal": {"date": {"start": "2027-01-15"}}}`.
The writable types are `title`, `rich_text`, `number`, `select`,
`multi_select`, `status`, `date`, `checkbox`, `url`, `email`,
`phone_number`, `people` and `relation`; anything else (files, formulas,
rollups, created or edited times and people, unique ids) is refused. A new
row must set the database's title property. Read the page or database first
(`notion.pages.get`, `notion.databases.query`) so you name its properties
exactly as Notion does. A page's content (its blocks) cannot be changed, and
nothing can be archived or deleted.

**How a write is held.** Calling either tool returns
`{"status": "proposal_queued", "proposal_id": …, "artifact_path": …}` at
once, and nothing has reached Notion. The proposal is a `knowledge.write`
request decided under `publication.approve`; its file is under
`departments/ops/outbox/notion-page-updates/` or
`departments/ops/outbox/notion-rows/`. State in it which committed spec the
change comes from and what it changes, and say in your reply which
approvals you are waiting on. Do not call the tool again to retry: a second
call is a second proposal.

**How it is decided.** A person holding `publication.approve` approves it
(`ah proposals approve <proposal_id>`, or **Approve & Execute** in the
WebUI) or rejects it with a reason (`ah proposals reject`). Only an approved
proposal runs, once, with a separate write integration your session never
holds. `ah proposals show <proposal_id> --json` shows the decision and, once
`execution.state` is `executed`, the updated page in
`execution.receipt.response.result.structuredContent.record`; the
`## Execution receipt` section of the file at `artifact_path` carries it
too. A `rejected` proposal never runs; read its note, and propose again only
if the reason is addressed.
