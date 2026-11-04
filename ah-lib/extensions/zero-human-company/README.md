# Zero-Human Autonomous Company

A Workspace Template for an unattended company or business unit. It has the
full-company skeleton of `solo-full-company` plus a circuit-breaker record
directory. Agent questions are answered by oracle consensus rather than waiting
in a human inbox, promotions and outward artifacts need approval from three
independent model families, and hard daily and monthly spend ceilings trip a
circuit-breaker.

Apply it with `ah workspace init --template zero-human-company`.

- **Roles:** `autonomous_governor` decides routine work and holds no
  `requirements.change`, `legal.approve`, or `org.change` grant. `human_trustee`
  holds every grant and is paged only when a circuit-breaker trips or a
  category outside the governor's grants needs a decision.
- **Heartbeats:** `autonomous-goal-dispatch`, `hourly-spend-and-policy-watchdog`,
  `daily-trustee-audit-digest`.
- **Options:** `promote_target`, `min_review_vendors` (3),
  `question_automation_mode`, `daily_spend_cap_usd`, `monthly_spend_cap_usd`.
