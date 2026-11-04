# Marketing and Docs Department

<!-- cspell:words hubspot -->

A Workspace Template for one growth and docs lead who drives product
positioning, competitor matrices, public documentation, the marketing website,
`llms.txt` validation, and SEO/GEO. Outward-facing content is drafted by agents
and held at the `publication.approve` gate until the owner approves it.

Apply it with `ah workspace init --template marketing-and-docs`.

- **Role:** `marketing_owner` holds `publication.approve`, `task.create`,
  `task.steer`, and `requirements.change`.
- **Heartbeats:** `daily-channel-monitor-and-draft`, `weekly-seo-geo-llms-audit`,
  `competitor-matrix-refresh`.
- **Recommended connectors (`--with`):** `hubspot-crm`,
  `google-analytics-search-console`, `cms-social-publisher`.
