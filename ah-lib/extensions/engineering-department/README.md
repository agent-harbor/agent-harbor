# Engineering Department

A Workspace Template for one engineering lead who owns architecture,
implementation, QA, and DevOps. The owner directs specification authoring,
milestone planning, sandboxed implementation, adversarial multi-vendor code
review, and automatic promotion of the `agents` branch to `dev`.

Apply it with `ah workspace init --template engineering-department`.

- **Role:** `engineering_owner` holds `requirements.change`, `task.create`,
  `task.steer`, `publication.approve`, and `spend.approve`.
- **Heartbeats:** `continuous-branch-promotion`, `daily-engineering-digest`,
  `nightly-test-debt-sweep`.
- **Options:** `promote_target`, `min_review_vendors`, `monthly_spend_cap_usd`.
