---
name: search-and-analytics-telemetry
description: Read GA4 reports and Search Console performance through the read-only google-analytics-search-console connector, detect CTR regressions and crawl problems, and file the findings for the marketing specs. Use when a marketing task needs traffic, conversion, search or indexing data. This connector changes nothing.
---

# Search and analytics telemetry

This skill is the telemetry step of the `marketing-operations` loop. The
connector's MCP server is `google-analytics`; every call goes through the
Connector Tool Gateway. It is **read-only by design**.

## Acquire

| Need                                   | Tool                                               |
| -------------------------------------- | -------------------------------------------------- |
| Any GA4 report (funnels, channels)     | `ga4.reports.run` (`dimensions`, `metrics`, dates) |
| Landing pages, bounce rate, key events | `ga4.reports.landing_pages`                        |
| The Search Console properties          | `gsc.sites.list`                                   |
| Queries, pages, countries, devices     | `gsc.search_analytics.query`                       |
| A page's index and crawl status        | `gsc.url_inspection.inspect`                       |
| CTR regressions between two periods    | `gsc.ctr_anomalies.detect`                         |

GA4 dimensions and metrics are API names (`sessionDefaultChannelGroup`,
`sessions`, `keyEvents`). A GA4 report returns at most 10000 rows and a
Search Console query 25000; page with `offset` and `start_row`.
`gsc.ctr_anomalies.detect` compares a baseline period with the current one
and reports the queries or pages whose CTR fell by at least
`min_relative_drop` with at least `min_impressions` impressions in both.

Save each pull as JSON under `${options.artifact_inbox_dir}/` exactly as
returned.

## Report

Write the regressions, their likely causes (position change, coverage or
crawl state) and the pages to fix into the workspace's marketing specs
(`specs/Marketing/`), citing the saved pulls. Any change to a page or a post
is a proposal through a publishing connector, never something this
connector does.
