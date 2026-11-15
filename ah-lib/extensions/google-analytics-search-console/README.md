# google-analytics-search-console — Agent Harbor Extension

The built-in, **strictly read-only** Google Analytics 4 & Search Console
connector
([Department SaaS Connectors](../../../specs/Department-SaaS-Connectors.md),
"Marketing, Growth & CRM Connectors"). It gives a marketing agent GA4
acquisition and conversion reports, landing pages with bounce rates, Search
Console query and page performance, URL index and crawl status, and CTR
regression detection between two periods.

## Contents

- `extension.toml` — the connector manifest: the `google-analytics` MCP
  server (`ah-mcp-connector google-analytics --mode read-only`), the
  `google-analytics-oauth` credential and the `[connector_policy]`.
- `skills/search-and-analytics-telemetry.md` — how the agent ingests and
  reports.

## Tool tiers

| Tier        | Tools                                                                                                |
| ----------- | ---------------------------------------------------------------------------------------------------- |
| Read-only   | GA4 reports and landing pages; Search Console sites, search analytics, URL inspection, CTR anomalies |
| Write-gated | **none**                                                                                             |
| Forbidden   | `*`: every tool not listed as read-only                                                              |

The token is sent only to `analyticsdata.googleapis.com` and
`searchconsole.googleapis.com`.

## Setup

```sh
ah credentials add --service google-analytics --credential google-analytics-oauth --kind oauth_subscription --client-id <ID>
ah claude --with google-analytics-search-console "Find last week's CTR regressions"
```

## Current limits

- The scheduled `0 7 * * *` CTR anomaly poll is not declared yet; run
  `gsc.ctr_anomalies.detect` from a session.
