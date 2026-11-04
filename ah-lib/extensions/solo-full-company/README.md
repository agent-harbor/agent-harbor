# Solo Full-Company Operating System

<!-- cspell:words brex pandadoc -->

A Workspace Template for one founder, or two to five co-founders, running
Engineering, Marketing, Finance, and Legal in one workspace. Every action,
decision, and deliverable is recorded as a durable textual artifact, so the
persistent oracles (`@coordinator`, `@spec-index`) can summarize across
departments without status meetings.

Apply it with `ah workspace init --template solo-full-company`.

- **Roles:** `founder_owner` holds every grant. `engineering_owner`,
  `marketing_owner`, and `finance_legal_owner` are optional; leave them unbound
  and every request category falls through to the founder.
- **Heartbeats:** `daily-cross-department-briefing`,
  `weekly-unit-economics-audit`, `weekly-marketing-ops-cycle`.
- **Options:** `promote_target`, `min_review_vendors`, `daily_briefing_cron`,
  `monthly_spend_cap_usd`.
- **Recommended connectors (`--with`):** `stripe-finance`,
  `mercury-brex-treasury`, `google-analytics-search-console`,
  `cms-social-publisher`, `docusign-pandadoc-legal`.

See the Workspace Templates specification for the full definition.
