<!-- cspell:disable -->

# Review clusters: blocksense workspace, infra repos, dev-guidelines policies

Token estimate = sum of member file bytes / 4 (primers excluded, derived excerpts included). Read-only survey; nothing submitted.

## Source-selection findings

- `~/metacraft/metacraft-dev-guidelines` is STALE (2026-08-22, 12 policies). The current checkout is `~/ah/dev/metacraft-dev-guidelines` (branch `latest`, 2026-11-12, 36 policies, ~204K tokens). Clusters use the current one.
- `~/metacraft/infra` has remote `metacraft-labs/workspace.git` (2026-08-22, main), not an infra URL: confirm before submitting.
- `~/blocksense` has no spec repo of its own beyond `blocksense-specs` (a checkout of blocksense-network/blocksense branch `spec`, last commit 2025-08-12), plus `BlocksenseOS`, `blocksense-oracle-runtime`, `block-explorer`. All are 2025 vintage; `blocksense-network/infra` has no markdown.
- Two files are not submittable as-is: `ah-infra/docs/Agent-Harbor-Production-Readiness.milestones.org` (1.10 MB, ~275K tokens, a single JSON contract block) and `ah-infra/docs/AWS-Agent-Harbor.status.org` (762 KB, ~190K tokens, 690 KB of which is a historical evidence log). Derived excerpts are used (see clusters).

## Cluster summary

| Cluster                                       | Est. tokens | Repo                                                            |
| --------------------------------------------- | ----------: | --------------------------------------------------------------- |
| `blocksense-protocol-core-spec`               |      26,576 | blocksense-specs (branch spec of blocksense-network/blocksense) |
| `blocksense-oracle-sdk-spec`                  |      23,346 | blocksense-specs + blocksense-oracle-runtime                    |
| `blocksenseos-tee-design`                     |      22,136 | BlocksenseOS                                                    |
| `blocksense-block-explorer-design`            |      39,311 | block-explorer                                                  |
| `blocksense-v1-contracts-and-public-docs`     |      28,774 | blocksense-specs                                                |
| `ah-infra-overview-budget-governance`         |      37,630 | ah-infra                                                        |
| `ah-infra-aws-runtime`                        |      35,953 | ah-infra + ah-vm-image-templates                                |
| `ah-infra-secrets-github-providers`           |      35,129 | ah-infra                                                        |
| `ah-infra-edge-and-messaging`                 |      38,972 | ah-infra                                                        |
| `ah-infra-readiness-contract-spine`           |      36,835 | ah-infra                                                        |
| `metacraft-infra-terraform-and-fleet-ops`     |      27,651 | metacraft-infra                                                 |
| `metacraft-infra-product-service-deployments` |      15,600 | metacraft-infra                                                 |
| `policies-git-branching-landing`              |      43,328 | metacraft-dev-guidelines                                        |
| `policies-ci-build-nix`                       |      41,476 | metacraft-dev-guidelines                                        |
| `policies-repo-code-quality-testing`          |      40,719 | metacraft-dev-guidelines                                        |
| `policies-ops-security-secrets`               |      46,157 | metacraft-dev-guidelines                                        |
| `policies-documentation-governance`           |      30,413 | metacraft-dev-guidelines                                        |

All clusters are under the 150K ceiling. Several are under 30K and are flagged as merge candidates in their notes.

## `blocksense-protocol-core-spec` (26,576 tokens)

- Repo: blocksense-specs (branch spec of blocksense-network/blocksense)
- Persona / rationale: Protocol/consensus architect judging the L1 design: litepaper, ordering/execution layers, object & ownership model, address allocation, passkey wallet discovery.
- Primer: `blocksense-specs/spec/content/README.md`, `blocksense-specs/spec/content/index.md`
- Seams: `blocksense-oracle-sdk-spec`, `blocksenseos-tee-design`
- Notes: Small (~30K incl. primer). Could be merged with blocksense-oracle-sdk-spec (~53K total) if one reviewer is preferred. spec/content/README.md is the Obsidian vault directory guide and doubles as primer. Source tree is old (last commit 2025-08-12); verify it is the live spec before spending a round.
- Files:
  - `blocksense-specs/spec/content/core/overview/blocksense-litepaper.md`
  - `blocksense-specs/spec/content/core/overview/software-component-architecture.md`
  - `blocksense-specs/spec/content/core/consensus/execution-layer/execution-layer-design-rationale.md`
  - `blocksense-specs/spec/content/core/consensus/ordering-layer/ordering-layer-design-rationale.md`
  - `blocksense-specs/spec/content/core/state-model/object-model.md`
  - `blocksense-specs/spec/content/core/state-model/object-ownership-apis.md`
  - `blocksense-specs/spec/content/core/state-model/predictable-address-allocation.md`
  - `blocksense-specs/spec/content/core/user-experience/passkey-wallet-discovery.md`

## `blocksense-oracle-sdk-spec` (23,346 tokens)

- Repo: blocksense-specs + blocksense-oracle-runtime
- Persona / rationale: Oracle-platform/SDK designer: oracle service lifecycle, costing/pricing markets, TEE verifiable compute, intersubjective consensus integration, CLI, framework architecture.
- Primer: `blocksense-specs/spec/content/README.md`, `blocksense-specs/spec/content/core/overview/software-component-architecture.md`
- Seams: `blocksense-protocol-core-spec`, `blocksenseos-tee-design`
- Notes: Two near-duplicate doc sets: blocksense-oracle-runtime/docs/_are the ChatGPT-generated originals of blocksense-specs oracle-system/sdk/_ (costing 8589 vs 8551 B, lifecycle 9130 vs 9116, SW component arch 7558 vs 7426, CLI 10470 vs 9666). Reviewing both lets an expert catch divergence, but consider dropping the oracle-runtime copies (-43K B) and keeping only blocksense-specs. blocksense-specs software-component-architecture is also in the core cluster (primer here). ~/blocksense/threads is a byte-identical branch checkout of oracle-runtime: excluded.
- Files:
  - `blocksense-specs/spec/content/oracle-system/consensus/intersubjective-consensus-integration.md`
  - `blocksense-specs/spec/content/oracle-system/sdk/oracle-service-costing.md`
  - `blocksense-specs/spec/content/oracle-system/sdk/oracle-service-lifecycle.md`
  - `blocksense-specs/spec/content/oracle-system/sdk/verifiable-computation-tee.md`
  - `blocksense-specs/spec/content/tooling/cli.md`
  - `blocksense-oracle-runtime/docs/Blocksense Oracle Framework Architecture.md`
  - `blocksense-oracle-runtime/docs/Blocksense SDK Documentation_ The`blocksense`CLI.md`
  - `blocksense-oracle-runtime/docs/Blocksense SDK_ Oracle Service Costing, Concurrency, and Pricing Markets.md`
  - `blocksense-oracle-runtime/docs/Blocksense SDK_ Oracle Service Lifecycle & Storage APIs.md`
  - `blocksense-oracle-runtime/docs/Blocksense Software Component Architecture.md`
  - `blocksense-oracle-runtime/README.md`
  - `blocksense-oracle-runtime/AGENTS.md`

## `blocksenseos-tee-design` (22,136 tokens)

- Repo: BlocksenseOS
- Persona / rationale: Confidential-computing / NixOS TEE engineer: BlocksenseOS design, threat model, security policy, build plan.
- Primer: `BlocksenseOS/README.md`
- Seams: `blocksense-oracle-sdk-spec`, `ah-infra-aws-runtime`
- Notes: Small (~23K). Repo last commit 2025-06-27: design may predate the oracle-sdk spec; DevelopmentPlan is a build-order plan, partly status. Reviewer should be told that attested-executor concepts overlap with AgentHarborOS (see agent-harbor platform specs) which is out of scope.
- Files:
  - `BlocksenseOS/docs/BlocksenseOS-Design.md`
  - `BlocksenseOS/docs/THREAT-MODEL.md`
  - `BlocksenseOS/docs/BlocksenseOS-DevelopmentPlan.md`
  - `BlocksenseOS/SECURITY.md`
  - `BlocksenseOS/AGENTS.md`

## `blocksense-block-explorer-design` (39,311 tokens)

- Repo: block-explorer
- Persona / rationale: Backend/data engineer + product reviewer: explorer PRD, page spec, event-sourced ingestion, DB schema, APIs, config, metrics, deployment, ADFS contract.
- Primer: `block-explorer/docs/PRD.md`, `block-explorer/AGENTS.md`
- Seams: `blocksense-protocol-core-spec`
- Notes: Drafts (v0.1-0.3, June 2025). PRD.md is both primer and member. ADFS.md describes the on-chain AggregatedDataFeedStore (seam with contracts/public docs cluster). DATABASE.md (26K B) and PAGE_DESCRIPTIONS.md (24K B) are the largest; could be split DB+events+APIs vs UX pages if reviewers want focus.
- Files:
  - `block-explorer/docs/ADFS.md`
  - `block-explorer/docs/BACKEND_APIs.md`
  - `block-explorer/docs/CONFIGURATION.md`
  - `block-explorer/docs/DATABASE.md`
  - `block-explorer/docs/DEPLOYMENT.md`
  - `block-explorer/docs/EVENT_SOURCING.md`
  - `block-explorer/docs/METRICS.md`
  - `block-explorer/docs/PAGE_DESCRIPTIONS.md`
  - `block-explorer/docs/PRD.md`

## `blocksense-v1-contracts-and-public-docs` (28,774 tokens)

- Repo: blocksense-specs
- Persona / rationale: Smart-contract / data-feed engineer: public docs site pages (data feeds, reporter node, contracts, noir compiler), spellbook, contract and component READMEs.
- Primer: `blocksense-specs/spec/content/README.md`
- Seams: `blocksense-protocol-core-spec`, `blocksense-block-explorer-design`
- Notes: Lower value: this is the v1 shipped product (public docs, READMEs, ops spellbook), not design specs. Lowest priority; run only if the v1/v2 transition story matters. If publishing results, remember the public-docs boundary applies.
- Files:
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/architecture/blockchain-integration/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/architecture/overview/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/deployed-contracts/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/integration-guide/using-data-feeds/aggregated-data-feed-store/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/integration-guide/using-data-feeds/cl-aggregator-adapter/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/integration-guide/using-data-feeds/cl-feed-registry-adapter/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/overview/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/reference-documentation/Overview/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/contracts/reference-documentation/contract/[contract]/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/data-feeds/creating-data-feeds/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/data-feeds/data-feed-types/price-feeds/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/data-feeds/feed/[feed]/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/data-feeds/overview/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/node-operations/reporter-node/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/page.mdx`
  - `blocksense-specs/apps/docs.blocksense.network/app/docs/the-blocksense-noir-compiler/noir-compiler/page.mdx`
  - `blocksense-specs/docs/spellbook.md`
  - `blocksense-specs/libs/ts/contracts/README.md`
  - `blocksense-specs/libs/ts/contracts/EXPERIMENTS.md`
  - `blocksense-specs/libs/aztec_contracts/README.md`
  - `blocksense-specs/apps/sequencer/README.md`
  - `blocksense-specs/libs/sdk/README.md`
  - `blocksense-specs/libs/ts/onchain-interactions/README.md`
  - `blocksense-specs/libs/ts/sol-reflector/README.md`
  - `blocksense-specs/apps/cli/README.md`
  - `blocksense-specs/apps/trigger-oracle/README.md`
  - `blocksense-specs/apps/data-feeds-config-generator/src/generation/initial/README.md`
  - `blocksense-specs/README.md`

## `ah-infra-overview-budget-governance` (37,630 tokens)

- Repo: ah-infra
- Persona / rationale: Cloud/FinOps platform lead: repo boundaries and agent merge authority, production runbook overview, GitHub Actions $0 budget model, cost allocation, Terraform root layering, status goals and milestones.
- Primer: `ah-infra/AGENTS.md`, `ah-infra/README.md`
- Seams: `ah-infra-aws-runtime`, `ah-infra-secrets-github-providers`, `ah-infra-readiness-contract-spine`
- Notes: The status.org excerpt is a DERIVED file (lines 1-75 "Document/Goal/pointer" + lines 10570-EOF "Milestones", ~71K B); generate with sed into a scratch file, do not submit the 762K B original. AWS-Agent-Harbor.runbook.md (46K B) is partly status narrative (session logs). BUDGETS.md header flags unshipped CI_RUNNER_MODE.
- Files:
  - `ah-infra/docs/AWS-Agent-Harbor.runbook.md`
  - `ah-infra/docs/BUDGETS.md`
  - `ah-infra/docs/runbooks/README.md`
  - `ah-infra/docs/runbooks/AWS-Cost-Allocation.runbook.md`
  - `ah-infra/docs/runbooks/Terraform-Root-Layering.runbook.md`
  - `ah-infra/docs/Agent-Harbor-Executor-Identity.status.org`
  - `ah-infra/deployment-lifecycle.json`
  - `ah-infra/agent-harbor-org.json`
  - `ah-infra/docs/AWS-Agent-Harbor.status.org#L1-75,L10570-EOF (derived excerpt)`

## `ah-infra-aws-runtime` (35,953 tokens)

- Repo: ah-infra + ah-vm-image-templates
- Persona / rationale: AWS/NixOS SRE: two-replica shared-server HA, RDS Multi-AZ PostgreSQL, elastic executor fleet, AMI pipeline, and the VM image templates that feed it.
- Primer: `ah-infra/AGENTS.md`, `ah-infra/docs/runbooks/Terraform-Root-Layering.runbook.md`
- Seams: `ah-infra-overview-budget-governance`, `ah-infra-secrets-github-providers`, `blocksenseos-tee-design`
- Notes: Shared-Server-HA is explicitly "records the completed transition" = part status log; Managed-PostgreSQL records a decision. ah-vm-image-templates (last commit 2026-06-02) is small and best reviewed alongside the AMI pipeline; ~/metacraft/ah-vm-image-templates is another checkout of the same repo (not used).
- Files:
  - `ah-infra/docs/runbooks/Agent-Harbor-Shared-Server-HA.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-Managed-PostgreSQL.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-Elastic-Executors.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-AMI-Pipeline.runbook.md`
  - `ah-infra/bootstrap/aws/agent-harbor-prod/README.md`
  - `ah-infra/terraform/aws/agent-harbor-prod/lambda/db-bootstrap/README.md`
  - `ah-infra/services/github-runners/README.md`
  - `ah-vm-image-templates/README.md`
  - `ah-vm-image-templates/docs/fork-and-customize.md`
  - `ah-vm-image-templates/docs/windows-arm-distribution.md`
  - `ah-vm-image-templates/windows/README.md`

## `ah-infra-secrets-github-providers` (35,129 tokens)

- Repo: ah-infra
- Persona / rationale: Security/IAM engineer: production secrets intake and rotation, GitHub org governance in Terraform, Stripe and OpenRouter provider wiring.
- Primer: `ah-infra/AGENTS.md`
- Seams: `ah-infra-overview-budget-governance`, `ah-infra-edge-and-messaging`, `policies-ops-security-secrets`
- Notes: IMPORTS.md (33K B) is an import inventory/log, low review value; drop to save ~8K tokens if needed. Overlaps with metacraft policy dev-credentials/deployment-security-architecture.
- Files:
  - `ah-infra/docs/runbooks/Agent-Harbor-Production-Secrets.runbook.md`
  - `ah-infra/docs/runbooks/GitHub-Secret-Rotation.runbook.md`
  - `ah-infra/docs/runbooks/GitHub-Governance-Terraform.runbook.md`
  - `ah-infra/terraform/github/agent-harbor-governance-prod/README.md`
  - `ah-infra/terraform/github/agent-harbor-governance-prod/DEFERRED.md`
  - `ah-infra/terraform/github/agent-harbor-governance-prod/IMPORTS.md`
  - `ah-infra/bootstrap/github/agent-harbor-governance-prod/README.md`
  - `ah-infra/bootstrap/github/agent-harbor-prod/README.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-Stripe-Terraform.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-OpenRouter.runbook.md`

## `ah-infra-edge-and-messaging` (38,972 tokens)

- Repo: ah-infra
- Persona / rationale: Edge/networking engineer: Cloudflare front-door worker, Cloudflare Terraform adoption, R2 release surface, inbound email (worker + SES), Twilio SPL number.
- Primer: `ah-infra/AGENTS.md`
- Seams: `ah-infra-secrets-github-providers`, `ah-infra-overview-budget-governance`
- Notes: inventory.md (23K B) is a generated resource inventory; keep only if reviewer should check adoption completeness.
- Files:
  - `ah-infra/docs/runbooks/Cloudflare-Front-Door-Worker.runbook.md`
  - `ah-infra/docs/runbooks/Cloudflare-Terraform-Adoption.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-Release-R2.runbook.md`
  - `ah-infra/docs/runbooks/Cloudflare-Inbound-Email-Worker.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-Inbound-Email.runbook.md`
  - `ah-infra/docs/runbooks/Agent-Harbor-SES.runbook.md`
  - `ah-infra/docs/runbooks/Twilio-SPL-US-Number.runbook.md`
  - `ah-infra/services/cloudflare/front-door-worker/README.md`
  - `ah-infra/services/cloudflare/inbound-email-worker/README.md`
  - `ah-infra/terraform/cloudflare/agent-harbor-prod/inventory.md`

## `ah-infra-readiness-contract-spine` (36,835 tokens)

- Repo: ah-infra
- Persona / rationale: Release/process auditor judging the machine-readable production-readiness contract: milestones, registries, authorization table, activation/deferred sets, rollout, role rollout, feature classification.
- Primer: `ah-infra/AGENTS.md`, `ah-infra/deployment-lifecycle.json`
- Seams: `ah-infra-overview-budget-governance`
- Notes: NOT submittable as-is: docs/Agent-Harbor-Production-Readiness.milestones.org is 1.10 MB (~275K tokens), 99.99% one JSON block (schema_version 77). Derived spine = the JSON minus six evidence-log keys (audit 272K B, mv03_compatibility_pages_deployment 218K, m01_frozen_bridge_transport_preparation 211K, durable_drafts_correction 119K, source_inventory 48K, durable_inventory_correction 45K) plus the prose, ~140K B (~35K tokens). Needs a small jq/python extraction (use a script, not a repomix include). The six dropped keys are append-only evidence and should be sampled, not reviewed.
- Files:
  - `ah-infra/docs/Agent-Harbor-Production-Readiness.milestones.org#production-readiness-contract minus {audit,mv03_compatibility_pages_deployment,m01_frozen_bridge_transport_preparation,durable_drafts_correction,source_inventory,durable_inventory_correction} (derived)`

## `metacraft-infra-terraform-and-fleet-ops` (27,651 tokens)

- Repo: metacraft-infra
- Persona / rationale: Platform SRE for the Metacraft fleet: Terraform roots (AWS/Cloudflare/Azure/GCP), environment onboarding, Cachix-to-forced-command deployment cutover, Attic cache, NetBird, runners, admin setup.
- Primer: `metacraft-infra/README.md`
- Seams: `metacraft-infra-product-service-deployments`, `policies-ci-build-nix`, `policies-ops-security-secrets`
- Notes: Checkout caveat: ~/metacraft/infra has remote metacraft-labs/workspace.git (not an infra repo URL) at 2026-08-22 on branch main; confirm this is the intended infra repo before submitting. deployment-production-cutover.md reads as a milestone (M8) status record; terraform-import-inventory.md is a table/log.
- Files:
  - `metacraft-infra/docs/admin-setup.md`
  - `metacraft-infra/docs/attic-cache-access.md`
  - `metacraft-infra/docs/deployment-production-cutover.md`
  - `metacraft-infra/docs/user-management.md`
  - `metacraft-infra/docs/terraform-import-inventory.md`
  - `metacraft-infra/docs/runbooks/Add-New-Environment.runbook.md`
  - `metacraft-infra/docs/runbooks/Cloudflare-Resource-Lifecycle.runbook.md`
  - `metacraft-infra/backends/README.md`
  - `metacraft-infra/tests/README.md`
  - `metacraft-infra/tests/integration-real/README.md`
  - `metacraft-infra/terraform/aws/codetracer-prod/README.md`
  - `metacraft-infra/terraform/aws/codetracer-staging/README.md`
  - `metacraft-infra/terraform/azure/codetracer-prod-plan-only/README.md`
  - `metacraft-infra/terraform/cloudflare/codetracer-prod/README.md`
  - `metacraft-infra/terraform/gcp/codetracer-prod-plan-only/README.md`
  - `metacraft-infra/services/attic/secrets/ROTATIONS.md`
  - `metacraft-infra/services/attic-substituter/README.md`
  - `metacraft-infra/services/netbird/README.md`
  - `metacraft-infra/machines/server/_windows-runner-001/README.md`
  - `metacraft-infra/machines/ci/secrets/cloudflare/README.md`

## `metacraft-infra-product-service-deployments` (15,600 tokens)

- Repo: metacraft-infra
- Persona / rationale: Service operator: self-hosted LLM inference on GPU servers, CodeTracer licensing servers (cloud monolith and on-prem), partner program staging template.
- Primer: `metacraft-infra/README.md`
- Seams: `metacraft-infra-terraform-and-fleet-ops`, `policies-ops-security-secrets`
- Notes: Small (~16K). Merge with metacraft-infra-terraform-and-fleet-ops (~44K together) if one round is preferred. partner-program-staging.md is "In Progress" template.
- Files:
  - `metacraft-infra/docs/llm-self-hosting.md`
  - `metacraft-infra/docs/llm-tools.md`
  - `metacraft-infra/docs/codetracer-license-server-deployment.md`
  - `metacraft-infra/docs/codetracer-onprem-license-server-deployment.md`
  - `metacraft-infra/docs/partner-program-staging.md`

## `policies-git-branching-landing` (43,328 tokens)

- Repo: metacraft-dev-guidelines
- Persona / rationale: Release/VCS process owner: branch model, PR gating, agents->dev promotion, internal-review PR prep, agent-harbor bumps, dependency revision alignment, issue recording.
- Primer: `metacraft-dev-guidelines/README.md`, `metacraft-dev-guidelines/agents/shared-agent-instructions.md`
- Seams: `policies-ci-build-nix`, `policies-repo-code-quality-testing`
- Notes: Uses ~/ah/dev/metacraft-dev-guidelines (branch latest, 2026-11-12, 36 policies). ~/metacraft/metacraft-dev-guidelines is STALE (2026-08-22, 12 policies, branching-policy 17K B vs 100K B now) and must not be used. branching-policy.md alone is ~25K tokens; verify policy and shared-agent-instructions do not contradict (merge-commit-only rule, agents branch).
- Files:
  - `metacraft-dev-guidelines/policies/branching-policy.md`
  - `metacraft-dev-guidelines/policies/how-to-promote-agents-to-dev.md`
  - `metacraft-dev-guidelines/policies/preparing-prs-for-internal-review.md`
  - `metacraft-dev-guidelines/policies/bumping-agent-harbor.md`
  - `metacraft-dev-guidelines/policies/dependency-revision-alignment.md`
  - `metacraft-dev-guidelines/policies/recording-issues.md`

## `policies-ci-build-nix` (41,476 tokens)

- Repo: metacraft-dev-guidelines
- Persona / rationale: CI/build engineer: workflow standards and runner labels, shared dev env, cross-repo builds, Nix flake conventions, reprobuild usage, repomix targets.
- Primer: `metacraft-dev-guidelines/README.md`, `metacraft-dev-guidelines/agents/shared-agent-instructions.md`
- Seams: `policies-git-branching-landing`, `policies-repo-code-quality-testing`
- Notes: Uses ~/ah/dev/metacraft-dev-guidelines (branch latest, 2026-11-12, 36 policies). ~/metacraft/metacraft-dev-guidelines is STALE (2026-08-22, 12 policies, branching-policy 17K B vs 100K B now) and must not be used. ci-workflow-standards.md is 117K B (~29K tokens) and likely has accreted per-incident detail; candidate for a dedicated pass.
- Files:
  - `metacraft-dev-guidelines/policies/ci-workflow-standards.md`
  - `metacraft-dev-guidelines/policies/ci-shared-dev-env.md`
  - `metacraft-dev-guidelines/policies/cross-repo-builds.md`
  - `metacraft-dev-guidelines/policies/writing-nix-flakes.md`
  - `metacraft-dev-guidelines/policies/using-reprobuild-in-nim-projects.md`
  - `metacraft-dev-guidelines/policies/adding-repomix-just-targets.md`

## `policies-repo-code-quality-testing` (40,719 tokens)

- Repo: metacraft-dev-guidelines
- Persona / rationale: Staff engineer: repo requirements and creation, code quality, Nim style/linters, recorder test requirements, continuous benchmarking, database design.
- Primer: `metacraft-dev-guidelines/README.md`, `metacraft-dev-guidelines/agents/shared-agent-instructions.md`
- Seams: `policies-ci-build-nix`, `policies-documentation-governance`
- Notes: Uses ~/ah/dev/metacraft-dev-guidelines (branch latest, 2026-11-12, 36 policies). ~/metacraft/metacraft-dev-guidelines is STALE (2026-08-22, 12 policies, branching-policy 17K B vs 100K B now) and must not be used. database-design-guidelines (32K B) and recorder-test-requirements are domain-specific; could be split out as a data/testing cluster.
- Files:
  - `metacraft-dev-guidelines/policies/repo-requirements.md`
  - `metacraft-dev-guidelines/policies/how-to-create-new-repositories.md`
  - `metacraft-dev-guidelines/policies/code-quality-guidelines.md`
  - `metacraft-dev-guidelines/policies/nim-style-guide.md`
  - `metacraft-dev-guidelines/policies/how-to-develop-custom-nim-linters.md`
  - `metacraft-dev-guidelines/policies/recorder-test-requirements.md`
  - `metacraft-dev-guidelines/policies/continuous-benchmarking.md`
  - `metacraft-dev-guidelines/policies/database-design-guidelines.md`

## `policies-ops-security-secrets` (46,157 tokens)

- Repo: metacraft-dev-guidelines
- Persona / rationale: Security/ops architect: deployment security architecture, dev credentials, license signing, hands-off ops, alerting, environment domains and dev certificates, install domains.
- Primer: `metacraft-dev-guidelines/README.md`, `metacraft-dev-guidelines/agents/shared-agent-instructions.md`
- Seams: `ah-infra-secrets-github-providers`, `metacraft-infra-product-service-deployments`
- Notes: Uses ~/ah/dev/metacraft-dev-guidelines (branch latest, 2026-11-12, 36 policies). ~/metacraft/metacraft-dev-guidelines is STALE (2026-08-22, 12 policies, branching-policy 17K B vs 100K B now) and must not be used. deployment-security-architecture.md is 67K B (~17K tokens). tests/deployment-security-planning.md and poc README are scratch-like; include as low-priority.
- Files:
  - `metacraft-dev-guidelines/policies/deployment-security-architecture.md`
  - `metacraft-dev-guidelines/policies/dev-credentials.md`
  - `metacraft-dev-guidelines/policies/license-signing-operations.md`
  - `metacraft-dev-guidelines/policies/hands-off-operations.md`
  - `metacraft-dev-guidelines/policies/minimize-manual-operator-steps.md`
  - `metacraft-dev-guidelines/policies/alerting-methodology.md`
  - `metacraft-dev-guidelines/policies/environment-domains-and-dev-certificates.md`
  - `metacraft-dev-guidelines/policies/product-install-domains.md`
  - `metacraft-dev-guidelines/policies/poc/dev-domain-cookie-semantics/README.md`
  - `metacraft-dev-guidelines/tests/deployment-security-planning.md`

## `policies-documentation-governance` (30,413 tokens)

- Repo: metacraft-dev-guidelines
- Persona / rationale: Documentation/governance lead: doc conventions, user docs, public-vs-private spec referencing, website content, project-management repos, systems of record, and the shared agent instructions.
- Primer: `metacraft-dev-guidelines/README.md`
- Seams: `policies-git-branching-landing`, `policies-repo-code-quality-testing`
- Notes: Uses ~/ah/dev/metacraft-dev-guidelines (branch latest, 2026-11-12, 36 policies). ~/metacraft/metacraft-dev-guidelines is STALE (2026-08-22, 12 policies, branching-policy 17K B vs 100K B now) and must not be used. shared-agent-instructions.md is also a primer for every policies cluster (primer duplication is intentional).
- Files:
  - `metacraft-dev-guidelines/policies/documentation-conventions.md`
  - `metacraft-dev-guidelines/policies/user-documentation.md`
  - `metacraft-dev-guidelines/policies/public-docs-referencing-specs.md`
  - `metacraft-dev-guidelines/policies/managing-web-site-content.md`
  - `metacraft-dev-guidelines/policies/project-management-repositories.md`
  - `metacraft-dev-guidelines/policies/systems-of-record.md`
  - `metacraft-dev-guidelines/agents/shared-agent-instructions.md`
  - `metacraft-dev-guidelines/fragments/public-docs-private-specs.md`
  - `metacraft-dev-guidelines/AGENTS.md`

## Unclustered / excluded

- `ah-infra/docs/AWS-Agent-Harbor.status.org` lines 76-10569: historical evidence log (690 KB, ~172K tokens). Status log, not a spec; the file itself says it is non-normative. Only the header and Milestones sections are used (derived excerpt in `ah-infra-overview-budget-governance`).
- `ah-infra/docs/Agent-Harbor-Production-Readiness.milestones.org`: six JSON keys (audit, mv03_compatibility_pages_deployment, m01_frozen_bridge_transport_preparation, durable_drafts_correction, source_inventory, durable_inventory_correction; ~910 KB) are append-only evidence. Excluded; sample only.
- `ah-infra/tests/*`, `ah-infra/checks`, `.github/workflows`: code/tests, out of scope. They are the contract-test counterparts of the readiness spine.
- `blocksense/` (older Mar-2025 copy of the blocksense repo) and `threads/` (byte-identical checkout of blocksense-oracle-runtime on branch `threads`): duplicates.
- `blocksense-specs`: .github/_(CODE_OF_CONDUCT, CONTRIBUTING, GITTIPS, SECURITY, SETUP, PR template), CHANGELOG.md, libs/ts/nextra-theme-docs/CHANGELOG.md (104 KB, third-party), libs/ts/ui README, apps/_/README boilerplate, config/generated README, `quartz-nix-packaging-analysis.md` (untracked scratch analysis), spec/quartz build outputs: boilerplate or tooling, not design.
- `BlocksenseOS/MAINTAINERS.md`, `.github/WORKFLOW_PATTERN.md`: governance boilerplate.
- `blocksense-oracle-runtime/third_party/**`, `examples/**`, `.github/copilot-instructions.md`: vendored or tooling.
- `metacraft-dev-guidelines/README.md`: used as primer only.
- `ah-infra/services/github-runners/README.md` and other short READMEs are included only where listed; `ah-infra/machines/server/_template/README.md` (289 B) skipped.
- `~/metacraft/ah-vm-image-templates`: another checkout of the same repo; not used.

## Stale / status-log flags

- Status logs: `AWS-Agent-Harbor.status.org`, `Agent-Harbor-Executor-Identity.status.org`, `deployment-production-cutover.md` (M8 record), `Agent-Harbor-Shared-Server-HA.runbook.md` (records a completed transition), `terraform-import-inventory.md`, `terraform/github/.../IMPORTS.md`, `terraform/cloudflare/.../inventory.md`, `partner-program-staging.md` (template, In Progress).
- Likely stale (2025): all blocksense repos; `blocksense-oracle-runtime/docs/*` duplicates `blocksense-specs/spec/content/oracle-system/*`.
- Suggested campaign order by expected value: policies-_(current, short, high leverage), ah-infra-_ (live production), blocksense-protocol-core-spec, blocksenseos-tee-design, then the rest.
