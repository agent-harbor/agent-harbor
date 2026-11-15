---
name: notion-mirror
description: Mirror Notion pages and databases (vendor registries, compliance checklists, roadmaps) into workspace Markdown through the read-only notion-knowledge connector. Use when an ops or legal task needs knowledge kept in Notion. The mirror is one way; this connector changes nothing.
---

# Notion mirror

The connector's MCP server is `notion`; every call goes through the
Connector Tool Gateway. It is **read-only**: it reads only what the
integration was shared.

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
the newest `last_edited_at` you saw, so the next mirror can ask only for
rows with `edited_after` that instant. If `blocks_truncated` is true, say so
in the file.

## Propose

Changes flow from committed workspace specs to Notion only through a human:
write the proposed change in the workspace and leave it for review. This
connector offers no write tool yet.
