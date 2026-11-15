# mercury-brex-treasury — Agent Harbor Extension

<!-- cspell:words brex brexapis -->

The built-in, **strictly read-only** Mercury & Brex treasury connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Finance & Billing Connectors"). It gives a finance agent account balances,
bank and card transactions and card statement periods for settlement
reconciliation, burn rate and runway.

## Contents

- `extension.toml` — the connector manifest: the `mercury-brex` MCP server
  (`ah-mcp-connector mercury-brex --mode read-only`), the
  `mercury-read-token` and `brex-read-token` credentials and the
  `[connector_policy]`.
- `skills/treasury-telemetry.md` — how the agent ingests and reports.

## Tool tiers

| Tier        | Tools                                                                                |
| ----------- | ------------------------------------------------------------------------------------ |
| Read-only   | Mercury accounts and transactions; Brex cash and card accounts and transactions      |
| Write-gated | **none**                                                                             |
| Forbidden   | `*`: every tool not listed as read-only (all wire, ACH, transfer and card mutations) |

The tokens are sent only to `api.mercury.com` and `platform.brexapis.com`.

## Setup

```sh
ah credentials add --service mercury --credential mercury-read-token --kind bearer_token --egress-host api.mercury.com
ah credentials add --service brex --credential brex-read-token --kind bearer_token --egress-host platform.brexapis.com
```

Issue read-only tokens at both banks.

## Current limits

- A launch needs both tokens in the vault.
- The daily statement export and the large-debit alert triggers are not
  declared yet.
