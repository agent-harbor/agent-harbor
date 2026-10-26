<!-- cspell:ignore untampered -->

# Review-Bench: Current State

Part of [Adversarial Code-Review Measurement](../Adversarial-Review-Measurement.md).
This page records what exists today, which the design pages build on.

Verified against `agents` @ `6dc3cca65` on 2026-10-23, re-checked at
`6f06c05e3`, and re-checked at `ad5099753` the same day: none of the cited code
or CLI spec changed in between.

- **One model per review run.** `ah review changes|codebase` takes one
  `--agent` and one `--model` (`ReviewCommonArgs` in `crates/ah-cli/src/review/mod.rs`),
  and the run plan the dispatcher hands the loop carries one `agent`
  (`ReviewRunPlan.agent` in `ah-lib/loops/review-fan-out.ts`). The lower layer
  already accepts more than that: each `ReviewerLaunch` in
  `ah-lib/loops/review-isolation.ts` carries its own `agent`, and accounts are
  already assigned per reviewer slot (`launchSlot` on the launch; the
  dispatcher fills the slots by calling `select_assignments` for the run's one
  agent in `crates/ah-cli/src/review/invocation.rs`).
- **The loop is an ah-lib workflow.** `ah-lib/workflows/review.ts` routes to
  `ah-lib/loops/review-fan-out.ts`. A project can replace policy hooks
  (`resolveExecution`, `nudgeBudget`, `conflictLoopMode`, `keepWorkspaces`) or
  the whole loop. `crates/ah-cli/tests/review_is_a_workflow.rs` guards against
  a second Rust implementation of the loop. It also pins the exact set of
  `ah review` subcommands, so adding one is a deliberate edit to that guard.
- **Findings are fix-first.** Reviewers confirm an issue, fix it, commit the
  fix in their own workspace and report it under `fixes_applied`, with the
  verification used. Issues they could not fix go under `blocking_issues`, and
  advisory ones under `warnings`. The schema gate (`ah-lib/loops/review-gates.ts`)
  checks a report's shape and that each claimed fix has a matching commit. It
  does not check whether a finding is true.
- **Reviewer branches are merged.** After collection, the loop always runs the
  coordinator merge (`ah review merge <run> --json`, unless interrupted). It
  builds a coordinator branch `ah-review/<run-id>` from the reviewer branches,
  and settles conflicts with `--loop`. The merge is not a policy hook. Only
  `--merge-policy` and `--push-policy` decide whether its result lands. When
  several contestants review the same task, their fixes to the same lines
  conflict by construction.
- **How a review runs is already configurable, and can be sequential.** The
  flags (`--reviewers`, `--working-copy`, `--jobs`, `--loop`, `--merge-policy`
  and others), the prompt assets and a project loop's policy hooks together
  decide it. `[[review_agents]]` entries are documented in
  [Configuration.md](../Configuration.md) with `name`, `model`, `blocking`,
  `prompt_file`, `trigger` and per-role `extensions`, and are parsed into
  `ReviewAgent` (`crates/ah-extensions/src/role.rs`). Today only their
  `extensions` are consumed, by the launcher's role-extras resolution
  (`crates/ah-cli/src/role_extras.rs`). `ah review` does not read the other
  fields: it neither adds such a role to a run nor honours its `model`.
  In-place review runs reviewers one after another, so each sees earlier
  fixes. Isolated review runs them concurrently, capped by `--jobs`. There is
  no way to describe a mixture of the two, or to make a step conditional.
- **Concurrent reviewers do not know about each other.** Isolated reviewers
  share nothing until the coordinator merge. `ah agent monitor` already carries
  `issue.confirmed`, a substrate-verified pointer to a confirmed defect
  ([Agent-Notification-Channel.md § An issue was confirmed](../Agent-Notification-Channel.md#an-issue-was-confirmed)).
  It is delivered to the confirming session's supervisor, not to its siblings.
  It also requires a durable artifact the substrate can check: an `issues/`
  file, or a `blocking_issues` entry in a structured report. A reviewer that
  confirms and fixes an issue in its own workspace writes its report only at
  the end, so it produces no such artifact while the duplication is happening.
- **The review manager decides, but records no per-finding verdicts.** Step 4
  of the long-horizon loop has the Manager Agent analyze reviewer reports and
  patches, merge them, verify the result and choose the next step. No validity
  verdict on an individual finding is recorded anywhere.
- **The fleet is moving to Agent Harbor.** The dotfiles `ai --ah-lite`
  launcher already runs agents through `ah`
  ([Credentials-Management.md § Stored accounts with the host HOME](../Credentials-Management.md#stored-accounts-with-the-host-home)
  describes how such a launch picks its account). Making it the default puts
  the operator's everyday agent sessions, and the `ah review` runs they start,
  under AH, where this measurement can observe them.
- **Repository-scoped routing can forbid a provider.** Repository account
  routing ([Credentials-Management.md § Repository-Scoped Provider and Account Routing & Restrictions](../Credentials-Management.md#repository-scoped-provider-and-account-routing--restrictions-))
  can exclude providers for a governed repository. A contestant, a supervisor or a
  check judge may therefore be ineligible for some reviews.
- **Neighbouring measurement does not cover this.** Arena mode ranks models by
  blind human pairwise votes on whole task outputs (ELO). It has no notion of
  individual findings or of their validity. Its platform leaderboard
  (`GET /api/v1/leaderboard/:category`) has per-category boards, and no
  review category. [Agent-Harbor-Benchmarks.md](../Agent-Harbor-Benchmarks.md)
  measures AH's own runtime overhead, not review quality.
- **Attested, untampered software already has a mechanism.** AgentHarborOS runs
  as a confidential VM on a byte-reproducible image, and its accepted
  measurements are published in an append-only log
  ([Sensitive-Store-Key-Custody.md § An AgentHarborOS confidential VM as holder](../Sensitive-Store-Key-Custody.md#an-agentharboros-confidential-vm-as-holder)).
  It is used today for key custody, not for contributing measurements.
- **The consumer has no input describing what a model's access is worth.** The
  `Auto` scoring function of the selection policy has no such input. Its reset
  planner names "a lightweight demand forecast" for its _reachable_ guardrail
  ([§ Weekly-Limit Resets and Capacity Planning](../Credentials-Management.md#weekly-limit-resets-and-capacity-planning-provider-gated)).
  That forecast is the selection work's own subsystem, not this one's.
