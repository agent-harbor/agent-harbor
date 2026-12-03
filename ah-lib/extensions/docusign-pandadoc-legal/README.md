# docusign-pandadoc-legal — Agent Harbor Extension

The built-in DocuSign & PandaDoc legal connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Legal, Ops & Knowledge Connectors"). It gives a legal agent the contract
intake queue (MSAs, DPAs, NDAs) with each document's signers and template
variables, diffs a contract clause by clause against the commercial-terms
playbook, and proposes PandaDoc documents and DocuSign draft envelopes from
templates, and sends for signature, that a person approves.

## Contents

- `extension.toml` — the connector manifest: the `docusign-pandadoc` MCP
  server (`ah-mcp-connector docusign-pandadoc --mode ${options.access_mode}`,
  default `write-gated`), the session's `docusign-oauth` and read-only
  `pandadoc-oauth` credentials, the executor's `pandadoc-write-oauth` and the
  `[connector_policy]` tool tiers.
- `skills/contract-intake.md` — how the agent ingests and compares
  contracts, and how a draft or send proposal is held and decided.

## Tool tiers

| Tier        | Tools                                                                                                                                                                                                              |
| ----------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| Read-only   | PandaDoc documents and details, DocuSign envelopes, clause diff against a playbook                                                                                                                                 |
| Write-gated | `pandadoc.documents.create_from_template` and `docusign.envelopes.create_draft` (`contracts.draft`), `pandadoc.documents.send` and `docusign.envelopes.send` (`contracts.send`), all decided under `legal.approve` |
| Forbidden   | `pandadoc.documents.delete`, `docusign.envelopes.delete`                                                                                                                                                           |

A write is held as a proposal under `departments/legal/outbox/` and runs
only once a `legal.approve` approver approves it. `:access_mode=read-only`
lists the read tools only. The PandaDoc tokens are sent only to
`api.pandadoc.com`. Signatory names and contact details are shielded as
`contract_signatory_pii` and `crm_contact_pii`. The clause diff runs in the
connector and sends nothing.

## Setup

```sh
ah credentials add --service docusign --credential docusign-oauth --kind oauth_subscription --client-id <ID> --egress-host <base-uri-host>
ah credentials add --service pandadoc --credential pandadoc-oauth --kind bearer_token --egress-host api.pandadoc.com
ah credentials add --service pandadoc --credential pandadoc-write-oauth --kind bearer_token --egress-host api.pandadoc.com
ah claude --with docusign-pandadoc-legal "Diff the Acme MSA against our commercial terms"
```

`pandadoc-oauth` is a PandaDoc OAuth access token with the `read` scope;
`pandadoc-write-oauth` one with `read write`. Only the server's executor of
an approved proposal receives `pandadoc-write-oauth`, never the session.

## Current limits

- A launch path that cannot broker the credentials refuses this connector
  (operator decision C); local and REST task launches broker them.
- DocuSign is not reached yet: an account's API lives on its own base URI
  host, and the per-tenant host template that would name it is pending
  approval. The DocuSign tools check their arguments and send nothing.
- A DocuSign draft or send is held and decided like a PandaDoc one, but an
  approved one fails without sending anything until DocuSign is reachable.
  Its executor credential is not declared yet either.
- The session still holds `docusign-oauth`, whose `signature` scope can
  write. The operator decided that the session holds no DocuSign credential
  and that the envelope listing runs, like the writes, only as an approved
  call; that change is pending.
- `ah credentials` has no PandaDoc sign-in: both PandaDoc tokens are sealed
  by hand.
- Downloading the signed PDF and the signature webhooks are not offered
  yet.
