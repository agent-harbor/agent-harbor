# Zero-Human Repository Maintainer

A Workspace Template for unattended maintenance of an open-source or internal
repository. Forge issue and pull-request webhooks feed triage; reported bugs are
reproduced in copy-on-write sandboxes, fixed with a regression test, passed
through a 3-vendor review gate, and merged when green, under a bounded daily
spend quota.

Apply it with `ah workspace init --template zero-human-maintainer`.

- **Roles:** `autonomous_maintainer` acts within its envelope.
  `human_maintainer` is paged on a security finding or a budget trip.
- **Trigger and heartbeats:** the `issue-and-pr-webhook-triage` webhook binding
  with a `*/20 * * * *` fallback sweep, and `daily-dependency-and-security-audit`.
- **Options:** `promote_target`, `min_review_vendors` (3),
  `question_automation_mode`, `daily_spend_cap_usd` (50), `monthly_spend_cap_usd`.
