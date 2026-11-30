---
name: contract-intake
description: Take in counterparty MSAs, DPAs and NDAs from PandaDoc and DocuSign and diff each clause by clause against the commercial-terms playbook, through the docusign-pandadoc-legal connector. Use when a legal task involves a contract in e-signature intake or a redline against the playbook.
---

# Contract intake

The connector's MCP server is `docusign-pandadoc`; every call goes through
the Connector Tool Gateway. Reads run directly; drafting from a template
and sending for signature are not available yet.

## Acquire

| Need                                    | Tool                                          |
| --------------------------------------- | --------------------------------------------- |
| The intake queue                        | `pandadoc.documents.list` (`status`, `query`) |
| One document's signers and variables    | `pandadoc.documents.details`                  |
| DocuSign envelopes changed since a date | `docusign.envelopes.list` (not reachable yet) |
| A clause diff against the playbook      | `legal.clauses.diff` (`document_markdown`)    |

`legal.clauses.diff` compares a contract's Markdown (clauses under
headings, such as a Google Docs export) with the playbook
`ah-lib/templates/Commercial-Terms-Quote-And-SLA.md`, or with the
`playbook_markdown` you pass (a standard MSA or DPA). It reports each
playbook clause as `matched` (with a CriticMarkup redline) or `missing`,
and each contract clause no playbook clause covers as `extra`. It sends
nothing.

## File

Save each contract's details and its clause diff as JSON, and the contract
itself as Markdown when you have it, under `${options.artifact_inbox_dir}/`
(one directory per counterparty, named by a slug of its name in lower-case
letters, digits and hyphens; each file named by the provider's document id),
exactly as returned. Summarise the
missing and changed clauses and what they mean for the deal in a Markdown
note beside them, citing the clause headings. Without the contract's text
there is no clause diff: the details name signers and variables, not
clauses, so the note says the body is missing and gives no clause verdict.

## Hand off

This connector writes nothing to PandaDoc or DocuSign. When a contract needs
a draft or a redlined response, put the proposed text in the Markdown note
for a person to act on.
