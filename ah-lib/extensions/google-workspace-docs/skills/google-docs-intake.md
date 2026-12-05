---
name: google-docs-intake
description: Ingest Google Docs contracts and Drive intake folders as Markdown with their suggestions and comment threads, and read Sheets tables, through the read-only google-workspace-docs connector. Use when a legal or ops task needs a document, its review comments or a spreadsheet range. This connector changes nothing.
---

# Google Docs intake

The connector's MCP server is `google-workspace`; every call goes through
the Connector Tool Gateway. It is **read-only**.

## Acquire

| Need                                  | Tool                                          |
| ------------------------------------- | --------------------------------------------- |
| What is in an intake folder           | `gdrive.files.list` (`google_docs_only`)      |
| A document as Markdown, with comments | `gdocs.documents.markdown`                    |
| Only the comment threads (paged)      | `gdocs.comments.list`                         |
| A table of a spreadsheet              | `gsheets.values.get` (`range` in A1 notation) |

`gdocs.documents.markdown` shows suggested edits inline as CriticMarkup
(`{++inserted++}`, `{--deleted--}`) and returns the comment threads both as
records and as `comments_markdown`.

## File

Save each counterparty contract as Markdown under
`${options.artifact_inbox_dir}/` (one file per document, named by a slug of
its title, in lower-case letters, digits and hyphens, and its document id),
with its comment threads appended and the document id and revision noted at
the top, exactly as returned. To compare it with the playbook, pass
`legal.clauses.diff` (the `docusign-pandadoc-legal` connector) the document
as it stands: without the comment threads, and with each pending suggestion
undone (drop `{++inserted++}` text, keep `{--deleted--}` text without its
markup). The diff reads its input as contract text, so a suggestion or a
quoted comment passed to it would look like operative wording. Save the diff
beside the file, and list in the note the pending suggestions that change a
clause.

## Propose

Replies and suggestions on a document are not available through this
connector. Write the proposed redline into the workspace (the clause diff's
redline is a starting point) and leave the decision to the legal approver.
