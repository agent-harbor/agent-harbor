# docusign-pandadoc-legal — Agent Harbor Extension

The built-in DocuSign & PandaDoc legal connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Legal, Ops & Knowledge Connectors"). It gives a legal agent the contract
intake queue (MSAs, DPAs, NDAs) with each document's signers and template
variables, and diffs a contract clause by clause against the
commercial-terms playbook. It is read-only for now (see Current limits).

## Contents

- `extension.toml` — the connector manifest: the `docusign-pandadoc` MCP
  server (`ah-mcp-connector docusign-pandadoc --mode read-only`), the
  `docusign-oauth` and `pandadoc-oauth` credentials and the
  `[connector_policy]` tool tiers.
- `skills/contract-intake.md` — how the agent ingests and compares
  contracts.

## Tool tiers

| Tier      | Tools                                                                              |
| --------- | ---------------------------------------------------------------------------------- |
| Read-only | PandaDoc documents and details, DocuSign envelopes, clause diff against a playbook |
| Forbidden | `pandadoc.documents.delete`, `docusign.envelopes.delete`                           |

The PandaDoc token is sent only to `api.pandadoc.com`. Signatory names and
contact details are shielded as `contract_signatory_pii` and
`crm_contact_pii`. The clause diff runs in the connector and sends nothing.

## Setup

```sh
ah credentials add --service docusign --credential docusign-oauth --kind oauth_subscription --client-id <ID> --egress-host <base-uri-host>
ah credentials add --service pandadoc --credential pandadoc-oauth --kind bearer_token --egress-host api.pandadoc.com
ah claude --with docusign-pandadoc-legal "Diff the Acme MSA against our commercial terms"
```

## Current limits

- DocuSign is not reached yet: an account's API lives on its own base URI
  host, and the per-tenant host template that would name it is pending
  approval. The DocuSign tools check their arguments and send nothing.
- Drafting a document or envelope from an approved template, and sending
  one for signature, are not offered: the catalog routes these writes to
  `legal.approve` or `publication.approve`, and how such a tool is routed is
  still to be decided, so the tools are in no tier and are refused.
- Downloading the signed PDF and the signature webhooks are not offered
  yet.
