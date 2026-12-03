---
name: contract-intake
description: Take in counterparty MSAs, DPAs and NDAs from PandaDoc and DocuSign and diff each clause by clause against the commercial-terms playbook, through the docusign-pandadoc-legal connector, and propose PandaDoc documents and DocuSign draft envelopes from templates, and sends for signature, for approval. Use when a legal task involves a contract in e-signature intake, a redline against the playbook, or a contract to draft or send.
---

# Contract intake

The connector's MCP server is `docusign-pandadoc`; every call goes through
the Connector Tool Gateway. Reads run directly. Writes never run in your
session: each one is held as a proposal that a person decides.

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

## Propose

A contract reaches PandaDoc or DocuSign only through a person's approval:

| Change                                           | Tool                                      |
| ------------------------------------------------ | ----------------------------------------- |
| Create a document from an approved template      | `pandadoc.documents.create_from_template` |
| Send a draft document for signature              | `pandadoc.documents.send`                 |
| Create a DocuSign draft envelope from a template | `docusign.envelopes.create_draft`         |
| Send a DocuSign draft envelope for signature     | `docusign.envelopes.send`                 |

`pandadoc.documents.create_from_template` takes `template_id`, `name` (1 to
255 characters) and `recipients` (1 to 50 entries
`{email, role, first_name?, last_name?}`). Every recipient needs the
template `role` it fills: PandaDoc adds one without a role as a CC, so the
tool refuses it. Optional: `tokens` (template variables, at most 100
`{name, value}` with distinct names) and `folder_id`. PandaDoc creates the
document asynchronously: it is `uploaded` at first and `draft` later.

`pandadoc.documents.send` takes `document_id` and an optional `subject` (at
most 255 characters) and `message` (at most 5000). PandaDoc emails the
recipients; there is no silent send. PandaDoc sends only a document in
`draft`, so read `pandadoc.documents.details` first and propose a send only
for a `draft` document. A template with an approval workflow answers the
send with `waiting_approval`: once it is approved in PandaDoc, propose the
send again. Nothing can be deleted.

`docusign.envelopes.create_draft` takes `account_id`, `template_id`,
`email_subject` (at most 100 characters, DocuSign's limit), an optional
`email_blurb` (at most 10000) and `template_roles` (1 to 50 entries
`{role_name, name, email}`, each role named once). It saves a draft
envelope (status `created`) and sends nothing to anyone.
`docusign.envelopes.send` takes `account_id` and `envelope_id`, and sends
only an envelope still in `created`; any other status is an error and
nothing is written. DocuSign is not reachable yet, so an approved DocuSign
write fails without sending anything: propose one only when the task asks
for DocuSign.

**How a write is held.** Calling any of these tools returns
`{"status": "proposal_queued", "proposal_id": …, "artifact_path": …}` at
once, and nothing has reached PandaDoc or DocuSign. A draft is a `contracts.draft`
request and a send a `contracts.send` request, both decided under
`legal.approve`; the file is under
`departments/legal/outbox/contract-drafts/` or
`departments/legal/outbox/signature-requests/`. State in it which template
and clause diff the document comes from, or which reviewed draft is being
sent, and say in your reply which approvals you are waiting on. Do not call
the tool again to retry: a second call is a second proposal, and a second
approved create is a second document.

**How it is decided.** A person holding `legal.approve` approves it
(`ah proposals approve <proposal_id>`, or **Approve & Execute** in the
WebUI) or rejects it with a reason (`ah proposals reject`). Only an approved
proposal runs, once, with a write credential your session never holds.
`ah proposals show <proposal_id> --json` shows the decision and, once
`execution.state` is `executed`, the document in
`execution.receipt.response.result.structuredContent.record` (a send adds
its recipients, without their signing links); the `## Execution receipt`
section of the file at `artifact_path` carries it too. A `rejected` proposal
never runs; read its note, and propose again only if the reason is
addressed.
