<!-- cspell:disable -->

# New questions (reconcile re049)

These are findings that hold and that a confirmation report sent to the operator. I matched each one against `questions/index.tsv` and the `Q-*.md` files by the decision it asks, and no existing question covers any of them. The session question files (`questions-d063.md`, `questions-d064.md`, `questions-d065.md`, `questions-d066.md`) hold the drafted wording, but they are not in this directory. The options below are as the reports and ledgers state them. Where a report gave only a recommendation, the alternatives come from its ledger entry.

## new:1 (d063 F19, usage-limits-and-telemetry, agent-harbor)

**Question.** A budget pause still needs an approval after the window that tripped it has rolled over, or after the policy no longer caps that unit. Should the session be able to resume without an approval?

**Options.** (a) Keep requiring an approval. (b) A plain resume re-checks the current caps and clears the hold when none of them blocks. (c) Release automatically.

**Report (reports/d063/report.md).**

> **Q1 (F19):** Once the window that tripped a budget pause has rolled over, or the policy no longer caps it, may the session resume without an approval? Options: (a) keep requiring an approval; (b) a plain resume re-checks the current caps and clears the hold when none blocks; (c) release automatically. Recommendation: (b).

The wording fix landed in agent-harbor `e847d9573` ("rolling" became "UTC calendar"). The resume rule is still undecided.

## new:2 (d064 F01, cov-platform-misc, platform)

**Question.** The sNDA and D3 make the Partner remove a departing engineer from the code-hosting team, but AH Eng ops owns that GitHub team (F1 step 3) and D3 has AH only confirm the removal. Who removes the engineer, and what happens when the audit check still finds the handle on the team?

**Options.** (a) AH removes the engineer when it receives D3, and the sNDA binds the Partner only to access on the Partner's side (recommended). (b) The Partner keeps the removal obligation, and the spec gives the Partner a means to act on the AH-owned team.

**Report (reports/d064/report.md).**

> **Q1 (F01).** Who removes a departing Partner engineer from the AH-owned GitHub team? Recommendation: AH removes it on D3 receipt, and the sNDA binds the Partner only to Partner-side access.

## new:3 (d064 F09, platform-admin-operations, platform)

**Question.** The Enterprise Admin Console requires SSR and forms that work without JavaScript, but Platform-Deployment-Topology serves the hosted WebUI as a CSR app shell, embedded or on Cloudflare Pages. Does the hosted WebUI run SSR, or does the hosted admin console drop the no-JS contract?

**Options.** (a) Hosted runs the existing SolidStart server build (recommended). (b) Drop the no-JS contract for the hosted admin console.

**Report (reports/d064/report.md).**

> **Q2 (F09).** Does the hosted WebUI run SSR, or does the hosted admin console drop no-JS? Recommendation: hosted runs the existing SolidStart server build.

## new:4 (d064 F14, platform-go-to-market, platform)

**Question.** Pager C sells per-department and per-campaign "hard spend circuit breakers", Pager D says caps stop compute only, and Platform-Commercial defines no customer caps for paid tiers. Do paid tiers get customer spend caps, and what does a cap stop?

**Options.** (a) Admission caps on compute and tokens: in-flight turns finish, and seats and storage are not capped (recommended). (b) No customer caps on paid tiers, and the pagers drop the claim.

**Report (reports/d064/report.md).**

> **Q3 (F14).** Do paid tiers get customer spend caps, and what does a cap stop? Recommendation: admission caps on compute and tokens, where in-flight turns finish and seats and storage are not capped.

## new:5 (d064 F18, platform-identity-access, platform)

**Question.** ECP §1.2 keys the epoch cache by (principal_id, session_id) with no tenant, while the exact match uses the epoch "bound to the resolved membership at mint/refresh". Which per-org epoch does a human session carry for an org it did not act in when it was minted?

**Options.** (a) Bind the epoch per (session, tenant) on first use (recommended). (b) Re-authorize on an org switch.

**Report (reports/d064/report.md).**

> **Q4 (F18).** Which per-org epoch does a human session carry for an org it did not act in at mint? Recommendation: bind per `(session, tenant)` on first use.

Related but not the same: Q-310, which asks where an ACP or Bearer caller's acting organization comes from.

## new:6 (d064 F19, platform-identity-access, agent-harbor)

**Question.** The specs read `team_id IS NULL` in three ways: visible through `OR team_id IS NULL`, visible to org operators, and a personal workspace that passes for its own user. Who sees a resource with no team?

**Options.** (a) Everyone in the org, through the predicate. (b) Its owner and the org operators, which is what the direct-route code does (recommended). (c) Only its own user, as a personal workspace.

**Report (reports/d064/report.md).**

> **Q5 (F19).** Who sees a `team_id IS NULL` resource? Recommendation: its owner and org operators, which is what the direct-route code does.

Related but not the same: Q-214, which asks what visibility an imported session gets.

## new:7 (d064 F28, platform-partner-program, platform)

**Question.** Nothing in §11, PA §14.7, D9 or G11 covers what happens at Partner termination to unexpired prepaid AH entitlements and outstanding wholesale invoices, or when Resold billing moves to Schelling Point. Who carries a Resold customer's prepaid term, and when does billing move?

**Options.** (a) Schelling Point honours terms that were already remitted, and unpaid wholesale is set off against the final statement (recommended). (b) The Partner stays liable for the remaining term until the customer is re-contracted.

**Report (reports/d064/report.md).**

> **Q6 (F28).** At Partner termination, who carries a Resold customer's prepaid term, and when does billing move? Recommendation: Schelling Point honours remitted terms, and unpaid wholesale is set off against the final statement.

Related but not the same: Q-307 (its F02 part asks what the 90-day transition window authorizes).

## new:8 (d065 F19, cov-codetracer-specs-misc-s3, codetracer-pm)

**Question.** Shared-DOM-Front-Ends D2 says a page reload rebuilds only the first tab and releases the client's other replay sessions. Should a reload keep every replay tab?

**Options.** (a) Keep today's rule. (b) Send a tab manifest in the reload handshake (recommended, with drafted wording in questions-d065.md). (c) Show a restore prompt.

**Report (reports/d065/report.md).**

> **F19:** should a page reload of the shared-DOM web front-end keep every replay tab? The options are (a) keep today's rule, (b) a tab manifest in the reload handshake, which I recommend and for which I drafted wording, or (c) a restore prompt.

## new:9 (d066 F02, workflow-graphs-and-triggers, agent-harbor)

**Question.** Some workflow runs block on something that can never clear: a `condition_unknown` computed only from immutable input, or an exhausted budget. Cancel is the only way such a run ends. How does a run leave a blocker like that?

**Options.** (a) Unknowns that depend only on input fail the run, and a manager or supervisor can raise a budget (recommended). (b) Every fixed blocker fails the run. (c) A successor run adopts the predecessor's receipts. (d) Keep the current behaviour and document cancel as the only exit.

**Report (reports/d066/report.md).**

> **Q1 (F02):** how does a workflow run leave a blocker that can never clear (an unknown computed from immutable input, or an exhausted budget)? Options: (a) input-only unknowns fail the run, and budgets can be raised by manager or supervisor; (b) every fixed blocker fails; (c) a successor run adopts the predecessor's receipts; (d) keep as is and document cancel as the only exit. Recommendation: (a).
