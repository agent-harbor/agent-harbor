<!-- cspell:disable -->

# Review clusters: reprobuild / runquota / nixos-modules / metacraft / grip / vivafolio / turing-db / ing3 specs

Read-only proposal. Token estimate = bytes/4 over `*.md`/`*.org` only (code excluded). Exact file lists are in `clusters-metacraft.json` (same directory); leftovers in `clusters-metacraft-unclustered.json`. `est_tokens` excludes primers (`primer_tokens` where given).

## Scope notes and deviations

- **Stale `~/metacraft` copies.** `~/metacraft/{reprobuild-specs,reprobuild,nixos-modules,vivafolio-docs}` are plain directories inside the `metacraft-labs/workspace` git repo (HEAD Aug 22 2026), not live clones; `~/metacraft/runquota` is a clone last committed May 2026. The live clones under `~/m/dev` are newer (reprobuild-specs HEAD Aug 27: 560 md/org files vs 340; nixos-modules Nov 11; runquota Oct 29). **I clustered `~/m/dev` copies** instead of following the "prefer ~/metacraft" rule; paths are repo-relative so they apply to either. Only `vivafolio-docs` exists solely in `~/metacraft`.
- **ing3-specs is a stale linked worktree of codetracer-specs** (branch ing3-refusal-semantics, Sept 2026 layout; codetracer-specs is ~8,160 commits ahead). Its 73 clusters are valid only for that snapshot; prefer the codetracer-specs partition. Listed here because it was in scope, but treat as lowest priority.
- grip-specs (14.3M tokens) and ing3-specs (9.1M) are far beyond reviewable; many clusters there are flagged OVERSIZE or are milestone logs (see notes).
- Cross-repo clusters (repo field with `+`) prefix every file as `<repo>:<path>`.
- Skipped worktrees: specs-chain-origins, specs-cpc, specs-ing3-rebase, specs-mdfix, specs-recorders, specs-sdk-split, specs-visual-converge (worktrees, skipped). codetracer-specs and codetracer-trace-format-spec: out of scope.
- reprobuild repo: only `docs/`, recipe/tool/cache design docs; `references/**` (vendored upstream docs, ~4.9M tokens) skipped.
- Existing recipes: reprobuild-specs `repomix`, `repomix-reprobuild-only` (whole repo, ~7 MB output, not per topic), `repomix-commercial-all`, `repomix-commercial-approved`; nixos-modules `repomix-terraform-shared`; runquota/reprobuild `repomix` (generic). Existing outputs in `~/Documents/repomix`: Reprobuild-Specs.md, GRIP-Specs.md, Terraform-Shared-Infrastructure.md, Metacraft-Back-Office-Database-Review.md, Metacraft-Partner-Program.md.

## Summary table

| Cluster                                              | Repo                                      | Est. tokens | Primer tokens | Flag                     |
| ---------------------------------------------------- | ----------------------------------------- | ----------: | ------------: | ------------------------ |
| rb-foundations-and-invariants                        | reprobuild-specs                          |         78K |            0K | past campaign            |
| rb-provider-protocols-and-composition                | reprobuild-specs                          |        111K |           20K | past campaign            |
| rb-dsl-package-model-and-stdlib                      | reprobuild-specs                          |        132K |           20K | past campaign            |
| rb-test-edges-daemons-and-resources                  | reprobuild-specs                          |        113K |           20K | past campaign            |
| rb-build-engine-and-incremental-invalidation         | reprobuild-specs                          |        106K |           20K | past campaign            |
| rb-store-and-local-caching                           | reprobuild-specs                          |         66K |           20K | past campaign            |
| rb-distributed-cache-and-peer-cache                  | reprobuild+reprobuild-specs               |         85K |           20K | past campaign            |
| rb-platform-monitoring-backends                      | reprobuild+reprobuild-specs               |         92K |           20K | past campaign            |
| rb-sandbox-and-io-monitor                            | reprobuild+reprobuild-specs               |        141K |           20K | past campaign            |
| rb-io-monitor-milestones-status                      | reprobuild-specs                          |        122K |            0K |                          |
| rb-locking-and-lock-files                            | reprobuild-specs                          |        145K |           20K | past campaign            |
| rb-workspace-milestones-status                       | reprobuild-specs                          |         99K |            0K |                          |
| rb-workspace-and-multirepo                           | reprobuild-specs                          |        108K |           20K | past campaign            |
| rb-home-profile-and-system-management                | reprobuild-specs                          |        119K |           20K | past campaign            |
| rb-language-conventions-and-cmake                    | reprobuild-specs                          |        127K |           27K | past campaign            |
| rb-from-source-recipes-and-bootstrap                 | reprobuild+reprobuild-specs               |         86K |           20K | past campaign            |
| rb-hcr-and-codetracer-integration                    | reprobuild-specs                          |         87K |           20K | past campaign            |
| rb-cli-surface                                       | reprobuild-specs                          |         64K |           20K | past campaign            |
| runquota-protocol-and-admission                      | reprobuild-specs+runquota                 |         37K |           18K | past campaign            |
| runquota-shared-memory-transport                     | reprobuild-specs                          |         45K |           18K | past campaign            |
| runquota-observation-store                           | reprobuild-specs+runquota                 |         31K |           18K | past campaign            |
| runquota-observation-store-milestones-status         | reprobuild-specs+runquota                 |        163K |            0K | OVER 150K                |
| reproos-image-installer-and-config                   | reprobuild+reprobuild-specs               |         74K |           20K | past campaign            |
| reproos-milestones-status                            | reprobuild+reprobuild-specs               |        112K |            0K |                          |
| reproos-attestation-and-remix                        | reprobuild-specs                          |         39K |           29K | past campaign            |
| vm-harness-and-multi-os-automation                   | nixos-modules+reprobuild+reprobuild-specs |         76K |           20K | past campaign            |
| ci-runner-fleet-and-binary-cache-deploy              | nixos-modules+reprobuild-specs            |        133K |           20K | past campaign            |
| rb-commercialization-scratch-research                | reprobuild-specs                          |         83K |            0K |                          |
| rb-cra-marketing-legal                               | reprobuild-specs                          |         63K |            5K |                          |
| rb-commercialization-strategy                        | reprobuild-specs                          |        103K |            5K | past campaign            |
| rb-test-and-benchmark-designs                        | reprobuild-specs                          |         14K |           20K | small, past campaign     |
| rb-prior-art-comparisons                             | reprobuild-specs                          |         12K |            0K | small, past campaign     |
| rb-milestones-master-log-flagged-oversize            | reprobuild-specs                          |        205K |            0K | OVER 150K                |
| rb-milestones-codetracer-test-runner-flagged         | reprobuild-specs                          |        124K |            0K |                          |
| rb-milestones-provider-impl-and-realize              | reprobuild-specs                          |        107K |            0K |                          |
| rb-milestones-catalog-and-provisioning               | reprobuild-specs                          |         64K |            0K |                          |
| rb-milestones-languages-recipes-bootstrap            | reprobuild-specs                          |        115K |            0K |                          |
| rb-status-docs-misc                                  | reprobuild+reprobuild-specs               |        103K |            0K | past campaign            |
| reprobuild-user-guide-and-agent-docs                 | reprobuild                                |         57K |            0K |                          |
| reprobuild-implementation-notes                      | reprobuild                                |         19K |            0K | small                    |
| nixos-modules-garm-runner-fleet                      | nixos-modules                             |         38K |            0K | past campaign            |
| nixos-modules-terraform-and-workspace-admin          | nixos-modules                             |         61K |            0K | past campaign            |
| back-office-database                                 | metacraft-specs                           |        873K |            0K | OVER 150K, past campaign |
| bod-core-design                                      | metacraft-specs                           |        144K |            0K |                          |
| bod-schema                                           | metacraft-specs                           |        143K |          124K |                          |
| bod-partner-finance                                  | metacraft-specs                           |        138K |            0K |                          |
| bod-privacy-reliability-integration                  | metacraft-specs                           |        146K |          124K |                          |
| bod-implementation-plan                              | metacraft-specs                           |        221K |          124K | OVER 150K                |
| partner-program                                      | metacraft-specs                           |        121K |            0K | past campaign            |
| cross-product-tenancy-and-shared-database            | metacraft-specs                           |         50K |           89K | past campaign            |
| customer-identity-sso                                | metacraft-specs                           |         82K |            2K |                          |
| metacraft-api-gateway                                | metacraft-specs                           |         75K |           11K |                          |
| metacraft-api-milestones                             | metacraft-specs                           |         99K |           37K |                          |
| metacraft-api-spikes                                 | metacraft-specs                           |         71K |           37K |                          |
| interactive-session-substrate                        | metacraft-specs                           |         30K |            0K |                          |
| shared-git-service                                   | metacraft-specs                           |         39K |           12K |                          |
| shared-vpn-service                                   | metacraft-specs                           |         42K |           12K |                          |
| shared-services-platform                             | metacraft-specs                           |         97K |            0K |                          |
| ci-runner-fleet-and-releases                         | metacraft-specs                           |        146K |            0K |                          |
| fleet-observability-and-cache-ops                    | metacraft-specs                           |         60K |            0K |                          |
| infra-governance-and-terraform                       | metacraft-specs                           |         35K |            0K |                          |
| repro-only-environments-and-test-amendments          | metacraft-specs                           |         47K |            0K | past campaign            |
| company-and-positioning                              | metacraft-specs                           |         20K |            0K | small                    |
| issues-fleet                                         | metacraft-specs                           |        109K |            0K |                          |
| issues-tooling-infra                                 | metacraft-specs                           |         80K |            0K |                          |
| issues-tooling-actions                               | metacraft-specs                           |         77K |            0K |                          |
| issues-back-office                                   | metacraft-specs                           |         40K |            0K |                          |
| vivafolio-protocol-and-contracts                     | vivafolio-specs                           |        127K |            0K |                          |
| vivafolio-hosted-saas                                | vivafolio-specs                           |         41K |            0K |                          |
| vivafolio-legacy-docs                                | vivafolio-specs                           |         81K |            0K |                          |
| vivafolio-marketing                                  | vivafolio-specs                           |         24K |            0K | small                    |
| turing-db-core                                       | turing-db-specs                           |          8K |            0K | small                    |
| backends-js-wasm-gpu                                 | grip-specs                                |        217K |            0K | OVER 150K                |
| backends-native-asm-cxx-and-registry                 | grip-specs                                |        327K |            0K | OVER 150K                |
| backends-zk-hdl-and-research                         | grip-specs                                |        181K |            0K | OVER 150K                |
| batteries-data-web-observability                     | grip-specs                                |        137K |            0K |                          |
| batteries-ecosystem-closure                          | grip-specs                                |        196K |            0K | OVER 150K                |
| batteries-ecosystem-closure-handoff                  | grip-specs                                |        124K |            0K |                          |
| batteries-governance-and-acceptance                  | grip-specs                                |        136K |            0K |                          |
| batteries-numeric-statistical                        | grip-specs                                |        116K |            0K |                          |
| batteries-scientific-and-ml                          | grip-specs                                |        218K |            0K | OVER 150K                |
| batteries-symbolic-algebra                           | grip-specs                                |         47K |            0K |                          |
| batteries-text-archive-handoffs-and-corrections      | grip-specs                                |        160K |            0K | OVER 150K                |
| batteries-text-document-archive                      | grip-specs                                |        148K |            0K |                          |
| batteries-ui-visualization-notebooks                 | grip-specs                                |        112K |            0K |                          |
| bootstrap-m0-runtime-and-c-backend                   | grip-specs                                |        162K |            0K | OVER 150K                |
| certified-core-proofs-and-verification               | grip-specs                                |        201K |            0K | OVER 150K                |
| codetracer-vivafolio-hcr-integrations                | grip-specs                                |         79K |            0K |                          |
| compiler-ir-queries-and-server                       | grip-specs                                |        283K |            0K | OVER 150K                |
| conformance-claims-and-registries                    | grip-specs                                |        312K |            0K | OVER 150K                |
| conformance-coverage-and-whole-surface-census        | grip-specs                                |        129K |            0K |                          |
| hosted-platform-and-stdlib-core                      | grip-specs                                |        188K |            0K | OVER 150K                |
| hosted-reactor-network-and-concurrency               | grip-specs                                |        213K |            0K | OVER 150K                |
| implementation-governance-and-roadmap                | grip-specs                                |        290K |            0K | OVER 150K                |
| language-semantics-memory-and-concurrency            | grip-specs                                |        192K |            0K | OVER 150K                |
| language-surface-and-grammar                         | grip-specs                                |        293K |            0K | OVER 150K                |
| m0-compiler-pipeline-contracts                       | grip-specs                                |        118K |            0K |                          |
| package-graph-and-reprobuild-distribution            | grip-specs                                |        184K |            0K | OVER 150K                |
| parser-and-lexical-frontier                          | grip-specs                                |        146K |            0K |                          |
| performance-audits                                   | grip-specs                                |        147K |            0K |                          |
| production-tooling                                   | grip-specs                                |        123K |            0K |                          |
| proof-library-and-tactics                            | grip-specs                                |        170K |            0K | OVER 150K                |
| release-profiles-security-and-alpha-gate             | grip-specs                                |        252K |            0K | OVER 150K                |
| self-hosting-stdlib-and-bootstrap-closure            | grip-specs                                |         90K |            0K |                          |
| test-graph-and-reprobuild-integration                | grip-specs                                |        146K |            0K |                          |
| translation-corpus-and-differential-probes           | grip-specs                                |        161K |            0K | OVER 150K                |
| turingdb-memwalk-and-serialization                   | grip-specs                                |         53K |            0K |                          |
| vertical-slice-acceptance-and-benchmarks             | grip-specs                                |        102K |            0K |                          |
| process-and-status-docs                              | ing3-specs                                |         35K |            0K |                          |
| mcp-embed-sdk-integrations                           | ing3-specs                                |         55K |            0K |                          |
| back-office-database-audit                           | ing3-specs                                |         25K |            0K | small, past campaign     |
| architecture-and-conventions                         | ing3-specs                                |        125K |            0K |                          |
| codetracer-ci                                        | ing3-specs                                |        147K |            0K |                          |
| recording-refactorings-and-type-contracts            | ing3-specs                                |        127K |            0K |                          |
| identity-and-licensing                               | ing3-specs                                |         87K |            0K | past campaign            |
| mcr-core-architecture-plans-status                   | ing3-specs                                |         99K |            0K |                          |
| native-backend-and-hcr                               | ing3-specs                                |        132K |            0K |                          |
| native-backend-and-hcr-plans-status                  | ing3-specs                                |        102K |            0K |                          |
| blocktracer-product-frontend                         | ing3-specs                                |         84K |            0K | past campaign            |
| blocktracer-plan                                     | ing3-specs                                |        101K |            0K | past campaign            |
| blocktracer-pipeline-security-deploy                 | ing3-specs                                |        123K |            0K | past campaign            |
| language-recorders                                   | ing3-specs                                |         65K |            0K |                          |
| language-recorders-plans-status                      | ing3-specs                                |        111K |            0K |                          |
| deepreview-spec                                      | ing3-specs                                |         73K |            0K |                          |
| deepreview-plan-gui-agentic                          | ing3-specs                                |         96K |            0K |                          |
| deepreview-plan-review-and-diff                      | ing3-specs                                |        100K |            0K |                          |
| isonim-core-and-tui                                  | ing3-specs                                |        141K |            0K |                          |
| isonim-editor                                        | ing3-specs                                |         60K |            0K |                          |
| isonim-editor-plans-status                           | ing3-specs                                |        108K |            0K |                          |
| isonim-platform                                      | ing3-specs                                |        136K |            0K |                          |
| value-origin-spec                                    | ing3-specs                                |         95K |            0K |                          |
| mcr-visual-replay-spec                               | ing3-specs                                |         62K |            0K |                          |
| marketing-and-website-nonspec                        | ing3-specs                                |         91K |            0K |                          |
| nim-compiler-tooling                                 | ing3-specs                                |         70K |            0K |                          |
| observability-platform-spec                          | ing3-specs                                |         47K |            0K |                          |
| observability-platform-plan                          | ing3-specs                                |        116K |            0K |                          |
| gui-planned-features                                 | ing3-specs                                |         79K |            0K |                          |
| gui-planned-features-plans-status                    | ing3-specs                                |        147K |            0K |                          |
| aztec-avm-and-noir-recorder-specs                    | ing3-specs                                |        104K |            0K |                          |
| launcher-and-packaging                               | ing3-specs                                |        109K |            0K |                          |
| launcher-and-packaging-plans-status                  | ing3-specs                                |        114K |            0K |                          |
| test-runner-framework                                | ing3-specs                                |        149K |            0K |                          |
| noir-studio                                          | ing3-specs                                |        117K |            0K | past campaign            |
| smart-contract-recorders-a                           | ing3-specs                                |        148K |            0K |                          |
| smart-contract-recorders-b                           | ing3-specs                                |        116K |            0K |                          |
| value-origin-milestones-oversize                     | ing3-specs                                |        382K |            0K | OVER 150K                |
| aztec-avm-milestones-oversize                        | ing3-specs                                |        437K |            0K | OVER 150K                |
| browser-replay-and-web                               | ing3-specs                                |         37K |            0K |                          |
| ctfs-evolution-plans                                 | ing3-specs                                |        100K |            0K |                          |
| mcr-emulator-contracts-and-perf                      | ing3-specs                                |        114K |            0K |                          |
| mcr-emulator-contracts-and-perf-plans-status         | ing3-specs                                |         51K |            0K |                          |
| mcr-async-signal-delivery                            | ing3-specs                                |        151K |            0K | OVER 150K                |
| mcr-hooking-and-interposition                        | ing3-specs                                |        124K |            0K |                          |
| mcr-hooking-and-interposition-plans-status           | ing3-specs                                |        144K |            0K |                          |
| mcr-stage0-landing-logs                              | ing3-specs                                |        762K |            0K | OVER 150K                |
| mcr-emulator-architecture-oversize                   | ing3-specs                                |        216K |            0K | OVER 150K                |
| mcr-visual-replay-milestones                         | ing3-specs                                |        129K |            0K |                          |
| artifact-store-sharing                               | ing3-specs                                |         51K |            0K |                          |
| testing-strategy                                     | ing3-specs                                |        104K |            0K |                          |
| testing-audits-and-known-failures                    | ing3-specs                                |         71K |            0K |                          |
| mcr-address-and-bootstrap-determinism                | ing3-specs                                |        153K |            0K | OVER 150K                |
| mcr-stage0-design-and-audits                         | ing3-specs                                |         44K |            0K |                          |
| mcr-windows-port                                     | ing3-specs                                |        153K |            0K | OVER 150K                |
| mcr-macos-port                                       | ing3-specs                                |         44K |            0K |                          |
| mcr-core-architecture                                | ing3-specs                                |        151K |            0K | OVER 150K, past campaign |
| mcr-cli-and-interfaces                               | ing3-specs                                |        102K |            0K |                          |
| gui-viewmodel-and-testing                            | ing3-specs                                |         58K |            0K |                          |
| gui-panes-layout-keyboard-etc                        | ing3-specs                                |        124K |            0K |                          |
| ctfs-reader-streams-and-refactors                    | ing3-specs                                |         85K |            0K |                          |
| ctfs-trace-format                                    | ing3-specs                                |        101K |            0K | past campaign            |
| isonim-editor-status                                 | ing3-specs                                |         89K |            0K |                          |
| isonim-render-stream-status                          | ing3-specs                                |        103K |            0K |                          |
| isonim-tui-milestones                                | ing3-specs                                |         74K |            0K |                          |
| mcr-windows-clr-milestones-oversize                  | ing3-specs                                |        163K |            0K | OVER 150K                |
| mcr-windows-cascade-inline-milestones                | ing3-specs                                |         58K |            0K |                          |
| mcr-windows-ctmcr-port-milestones-oversize           | ing3-specs                                |        268K |            0K | OVER 150K                |
| mcr-planned-work-milestones-misc                     | ing3-specs                                |        151K |            0K | OVER 150K                |
| mcr-stage0-and-platform-milestones-oversize          | ing3-specs                                |        170K |            0K | OVER 150K                |
| mcr-emulator-target-architecture-milestones-oversize | ing3-specs                                |        262K |            0K | OVER 150K                |
| mcr-hardware-trace-oracle-milestones                 | ing3-specs                                |         73K |            0K |                          |
| mcr-cross-task-and-runtime-replay                    | ing3-specs                                |        104K |            0K |                          |

Totals: 181 clusters, 22367K clustered tokens (files can be in more than one cluster; sums may double count).

## Clusters (details)

### rb-foundations-and-invariants (reprobuild-specs, ~78K tokens, 25 files)

- **Persona / rationale:** Principal build-systems architect: is the top-level story (invariants, terminology, failure semantics, status vocabulary, repository layout) coherent and free of contradictions?
- **Primer:** (none)
- **Seams:** rb-dsl-package-model-and-stdlib, rb-build-engine-and-incremental-invalidation, rb-cli-surface
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Also the primer source for every rb-_cluster. Retired-Names.md is a deliberate gravestone file. Replaces/_, .agents/product-marketing.md and skills/\* are agent-onboarding/non-spec.

### rb-provider-protocols-and-composition (reprobuild-specs, ~111K tokens, 21 files)

- **Persona / rationale:** Language/tooling architect: project-provider protocols, graph production, cross-project composition and edge references, interface artifacts, typed extensions.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-dsl-package-model-and-stdlib, rb-build-engine-and-incremental-invalidation, rb-workspace-and-multirepo
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Over the 150K soft limit (borderline): if needed drop Project-Provider-Runtime-Protocol.milestones.org (23K) and tools/prototypes/v8/COMPOSITION_M0_SURVEY.md.

### rb-dsl-package-model-and-stdlib (reprobuild-specs, ~132K tokens, 17 files)

- **Persona / rationale:** DSL/package-manager designer: Nim project DSL, Package-Model, staged evaluation, typed tools, three-mode convention system, stdlib, generated config.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-provider-protocols-and-composition, rb-language-conventions-and-cmake, rb-home-profile-and-system-management
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Package-Model.md (37K tokens) is the largest single spec; upstream-bugs/\* are Nim compiler bug reports (non-spec, included only as Nim risk context).

### rb-test-edges-daemons-and-resources (reprobuild-specs, ~113K tokens, 17 files)

- **Persona / rationale:** Test-infrastructure and daemon engineer: named runnable edges/targets, test fixtures and certificates, local daemons/control plane, resource leases.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-build-engine-and-incremental-invalidation, rb-hcr-and-codetracer-integration, runquota-protocol-and-admission
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Test-Edges-And-Parallel-Runner.milestones.org and Named-Targets.milestones.org are milestone logs.

### rb-build-engine-and-incremental-invalidation (reprobuild-specs, ~106K tokens, 13 files)

- **Persona / rationale:** Build-engine/scheduler expert (Bazel/Buck2/BuildXL background): scheduling, invalidation, hermeticity, observed-input policy, determinism and soft rebuild.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-store-and-local-caching, rb-sandbox-and-io-monitor, rb-test-edges-daemons-and-resources
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet.

### rb-store-and-local-caching (reprobuild-specs, ~66K tokens, 11 files)

- **Persona / rationale:** Content-addressed storage / cache expert: CAS, per-edge action cache, store layout and multi-user store daemon.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-distributed-cache-and-peer-cache, rb-build-engine-and-incremental-invalidation, rb-sandbox-and-io-monitor
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Could be merged with rb-distributed-cache-and-peer-cache (~150K combined) for a whole-caching review.

### rb-distributed-cache-and-peer-cache (reprobuild+reprobuild-specs, ~85K tokens, 21 files)

- **Persona / rationale:** Distributed-systems/security expert: peer cache protocol, BearSSL crypto stand-in closure, binary caches, federation, repository index, binary-cache fleet.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-store-and-local-caching, ci-runner-fleet-and-binary-cache-deploy
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Peer-Cache-_-Demonstration.md are generated reports, not specs (stale crypto stand-ins); recipes/cache/_ are cache design docs in the reprobuild repo (BINARY-CACHE-IMPL-GAP is dated 2026-06-14, likely stale).

### rb-platform-monitoring-backends (reprobuild+reprobuild-specs, ~92K tokens, 12 files)

- **Persona / rationale:** macOS/Windows platform engineer: EndpointSecurity, chained-fixups interposition, adversarial hardening, Windows system resources and multi-OS runtimes.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-sandbox-and-io-monitor, vm-harness-and-multi-os-automation
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Mostly status/hardening-milestone content (Windows-System-Resources, docs/windows-system-resources-status.md are status docs).

### rb-sandbox-and-io-monitor (reprobuild+reprobuild-specs, ~141K tokens, 22 files)

- **Persona / rationale:** OS-security/syscall-interposition expert: sandbox, monitor hook shim, io-mon lossless capture, privilege elevation, Linux third-party sandbox.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-platform-monitoring-backends, rb-io-monitor-milestones-status, rb-build-engine-and-incremental-invalidation
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. io-mon-Lossless-Event-Capture.md supersedes an earlier design (corrective spec).

### rb-io-monitor-milestones-status (reprobuild-specs, ~122K tokens, 3 files)

- **Persona / rationale:** Milestone logs for in-process monitor hosting and the io-mon decomposed host API (status, not normative).
- **Primer:** (none)
- **Seams:** rb-sandbox-and-io-monitor
- **Notes:** Status/milestone docs - review only to check spec-vs-implementation drift.

### rb-locking-and-lock-files (reprobuild-specs, ~145K tokens, 15 files)

- **Persona / rationale:** Package-manager/lockfile designer: lock solving, unified locking and hooks, named lock files (+test corpus), push-hook publication.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-workspace-and-multirepo, rb-cli-surface
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Named-Lock-Files.md is marked "Approved design (2026-08-18). Nothing is implemented" - good review candidate.

### rb-workspace-milestones-status (reprobuild-specs, ~99K tokens, 3 files)

- **Persona / rationale:** Workspace milestone logs (status, not normative).
- **Primer:** (none)
- **Seams:** rb-workspace-and-multirepo
- **Notes:** Status docs.

### rb-workspace-and-multirepo (reprobuild-specs, ~108K tokens, 15 files)

- **Persona / rationale:** Multi-repo workflow expert: workspace manifests, membership model, develop mode, cross-repo source consumption, workspace CLI (sync/switch/branch).
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-locking-and-lock-files, rb-cli-surface, rb-home-profile-and-system-management
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Workspace-Membership-Model.md supersedes the earlier includes+project model; the older one may still be referenced by Workspace-Manifests.md.

### rb-home-profile-and-system-management (reprobuild-specs, ~119K tokens, 58 files)

- **Persona / rationale:** Config-management expert (home-manager/NixOS/Terraform background): home profile intent/generations/resources, system apply, catalogs adapters, Nix coexistence, direnv hook.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-dsl-package-model-and-stdlib, rb-workspace-and-multirepo, reproos-image-installer-and-config
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Profile-Migration-Patterns.md and Profile-Compilation-Model.md reference a superseded design; check. CLI/home*, CLI/system*, CLI/infra/\* command pages are included here, not in rb-cli-surface.

### rb-language-conventions-and-cmake (reprobuild-specs, ~127K tokens, 49 files)

- **Persona / rationale:** Polyglot build expert: per-language convention mappings (47 languages), Mode-2 CMake generator.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md, Three-Mode-Convention-System.md
- **Seams:** rb-dsl-package-model-and-stdlib, rb-from-source-recipes-and-bootstrap
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Language-Conventions/\* are ~2K-token templated pages; could be reviewed as a batch for consistency. CMake generator milestones included.

### rb-from-source-recipes-and-bootstrap (reprobuild+reprobuild-specs, ~86K tokens, 37 files)

- **Persona / rationale:** Distro/bootstrap engineer: from-source recipes, bootstrap chain (hex0/tcc/gcc/musl/systemd), catalog schemas, Linux third-party packages.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-language-conventions-and-cmake, reproos-image-installer-and-config, rb-milestones-languages-recipes-bootstrap
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. recipes/\*_/AUDIT.md files are audit notes next to recipe code (semi-spec); reprobuild/recipes/_ paths prefixed "reprobuild:".

### rb-hcr-and-codetracer-integration (reprobuild-specs, ~87K tokens, 16 files)

- **Persona / rationale:** Linker/debugger expert: hot code reloading design (incremental linker, trampolines, dispatch patching, debugger integration) and CodeTracer subset/CI sharding.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-test-edges-daemons-and-resources, rb-sandbox-and-io-monitor
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Test-Designs/Reprobuild-HCR\* are test plans.

### rb-cli-surface (reprobuild-specs, ~64K tokens, 55 files)

- **Persona / rationale:** CLI/UX reviewer: command-by-command spec for the repro CLI and parameter patterns.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-workspace-and-multirepo, rb-locking-and-lock-files, rb-home-profile-and-system-management
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Workspace/lock/push/hooks/home/system/infra command pages live in their subsystem clusters; this holds the remaining ones.

### runquota-protocol-and-admission (reprobuild-specs+runquota, ~37K tokens, 12 files)

- **Persona / rationale:** Systems/IPC expert: RunQuota resource lease protocol, client libraries, repository layout, socket baseline, tests/benchmarks.
- **Primer:** RunQuota-Protocol-And-Client-Libraries.md, Glossary.md
- **Seams:** runquota-shared-memory-transport, runquota-observation-store, rb-test-edges-daemons-and-resources
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. No standalone spec exists in the runquota repo itself (specs live in reprobuild-specs); RunQuota-Socket-Baseline-M1.md is a measurement report.

### runquota-shared-memory-transport (reprobuild-specs, ~45K tokens, 5 files)

- **Persona / rationale:** Lock-free/shared-memory expert: shm structures, transport, preemption study, queue library.
- **Primer:** RunQuota-Protocol-And-Client-Libraries.md, Glossary.md
- **Seams:** runquota-protocol-and-admission, runquota-observation-store
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. RunQuota-Shared-Memory-Structures.md: "designed, not implemented".

### runquota-observation-store (reprobuild-specs+runquota, ~31K tokens, 6 files)

- **Persona / rationale:** Embedded-database/telemetry expert: RunQuota observation store design and implemented database/stats-table docs.
- **Primer:** RunQuota-Protocol-And-Client-Libraries.md, Glossary.md
- **Seams:** runquota-protocol-and-admission, runquota-shared-memory-transport
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Spec is only 11K tokens; its milestones file (122K) is its own status cluster. runquota:docs/database.md is the implemented schema doc.

### runquota-observation-store-milestones-status (reprobuild-specs+runquota, ~163K tokens, 26 files)

- **Persona / rationale:** M-series milestone log for the observation store (status), plus runquota repo issues/.
- **Primer:** (none)
- **Seams:** runquota-observation-store
- **Notes:** OVER 150K (163K tokens). FLAG: 122K-token milestone log; issues/\* (25 dated issue files, ~42K tokens incl. an 18K Windows daemon-deadline issue) are defect records, not specs - listed under unclustered in the md.

### reproos-image-installer-and-config (reprobuild+reprobuild-specs, ~74K tokens, 18 files)

- **Persona / rationale:** OS-distribution architect: ReproOS vision, configuration architecture, disko port, installer PRD, image recipes.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** reproos-attestation-and-remix, reproos-milestones-status, rb-home-profile-and-system-management, rb-from-source-recipes-and-bootstrap
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet.

### reproos-milestones-status (reprobuild+reprobuild-specs, ~112K tokens, 9 files)

- **Persona / rationale:** ReproOS MVP/DE PoC milestone logs (status).
- **Primer:** (none)
- **Seams:** reproos-image-installer-and-config
- **Notes:** Status docs; docs/wayland-de-\*.md and multi-de-login-selection.md are implementation notes.

### reproos-attestation-and-remix (reprobuild-specs, ~39K tokens, 9 files)

- **Persona / rationale:** TEE/attestation and supply-chain security expert: remote attestation, remix protocol/registry/trust, verified inference, Agent Harbor integration.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md, ReproOS.md
- **Seams:** reproos-image-installer-and-config, ci-runner-fleet-and-binary-cache-deploy
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Downstream of Agent Harbor (AgentHarborOS); seam with agent-harbor platform specs (out of scope here). Includes Research/Commercialization-Options/ReproOS-Commercialization.md.

### vm-harness-and-multi-os-automation (nixos-modules+reprobuild+reprobuild-specs, ~76K tokens, 12 files)

- **Persona / rationale:** VM/test-infrastructure engineer: VM harness, multi-OS automation campaign, Tart macOS VMs, destructive-gate envs, nixos-modules virtualisation docs.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** ci-runner-fleet-and-binary-cache-deploy, rb-platform-monitoring-backends
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Cross-repo: files prefixed "reprobuild-specs:", "reprobuild:", "nixos-modules:".

### ci-runner-fleet-and-binary-cache-deploy (nixos-modules+reprobuild-specs, ~133K tokens, 23 files)

- **Persona / rationale:** CI-infrastructure/SRE: ephemeral Incus/GARM runners, production runners and shared store, Windows runner cache deploy, deploy agent, nixos-modules deployment runbooks.
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** nixos-modules-garm-runner-fleet, rb-distributed-cache-and-peer-cache, vm-harness-and-multi-os-automation
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Cross-repo (reprobuild-specs + nixos-modules docs/deployment). Production-Runners-And-Shared-Store.milestones.org and Windows-Runner-Binary-Cache-Deploy.milestones.org are large milestone logs.

### rb-commercialization-scratch-research (reprobuild-specs, ~83K tokens, 34 files)

- **Persona / rationale:** Raw per-competitor/market research notes (scratch) backing the commercialization options.
- **Primer:** (none)
- **Seams:** rb-commercialization-strategy
- **Notes:** Scratch notes; excluded from existing repomix-commercial-all target; duplicates present (determinate-systems/determinate_systems, live++/liveplusplus, aspect/aspect_build) - stale/dup.

### rb-cra-marketing-legal (reprobuild-specs, ~63K tokens, 23 files)

- **Persona / rationale:** Go-to-market reviewer: CRA compliance offering, website IA/copy/blind tests, legal readiness.
- **Primer:** Reprobuild-Overview.md
- **Seams:** rb-commercialization-strategy
- **Notes:** Not design specs; marketing and compliance content.

### rb-commercialization-strategy (reprobuild-specs, ~103K tokens, 21 files)

- **Persona / rationale:** Business/product strategist: commercialization options, roadmap, competitor compendium, economies of scale.
- **Primer:** Reprobuild-Overview.md
- **Seams:** rb-cra-marketing-legal, reproos-attestation-and-remix
- **Notes:** Past campaign baseline: Justfile targets repomix-commercial-all / repomix-commercial-approved (this cluster + technical context). Business, not technical design. Ecosystem-Competitor-Compendium.md is 56K tokens.

### rb-test-and-benchmark-designs (reprobuild-specs, ~14K tokens, 16 files)

- **Persona / rationale:** Test/benchmark plan reviewers (small).
- **Primer:** Reprobuild-Overview.md, Glossary.md, Core-Invariants.md, Status-Taxonomy-And-Roadmap.md, Design-Review-Guide.md
- **Seams:** rb-hcr-and-codetracer-integration, runquota-protocol-and-admission
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Only ~14K tokens: better appended as seam context to the clusters it tests. HCR test designs live in rb-hcr-and-codetracer-integration; RunQuota ones in runquota-protocol-and-admission.

### rb-prior-art-comparisons (reprobuild-specs, ~12K tokens, 18 files)

- **Persona / rationale:** Prior-art comparison notes (Bazel/Buck2/BuildXL/Nix/...). Deliberately excluded from the existing repomix bundle.
- **Primer:** (none)
- **Seams:** rb-foundations-and-invariants
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Evolving-in-the-open reference material; low review value.

### rb-milestones-master-log-flagged-oversize (reprobuild-specs, ~205K tokens, 1 files)

- **Persona / rationale:** Master milestone log for the whole project (status, not spec).
- **Primer:** (none)
- **Seams:** (none)
- **Notes:** OVER 150K (205K tokens). FLAG: 205K tokens, exceeds limit; single file, would need splitting by milestone section. Status doc.

### rb-milestones-codetracer-test-runner-flagged (reprobuild-specs, ~124K tokens, 1 files)

- **Persona / rationale:** Milestone plan for CodeTracer test-runner / reprobuild suite modernization.
- **Primer:** (none)
- **Seams:** rb-hcr-and-codetracer-integration
- **Notes:** FLAG: 124K tokens status doc; (cross-links codetracer-specs).

### rb-milestones-provider-impl-and-realize (reprobuild-specs, ~107K tokens, 3 files)

- **Persona / rationale:** Milestone logs for standard provider implementation and realize-closure/catalog expansion.
- **Primer:** (none)
- **Seams:** rb-provider-protocols-and-composition, rb-from-source-recipes-and-bootstrap
- **Notes:** Status docs.

### rb-milestones-catalog-and-provisioning (reprobuild-specs, ~64K tokens, 2 files)

- **Persona / rationale:** Milestone logs for builtin catalog, home profile provisioning, languages expansion.
- **Primer:** (none)
- **Seams:** rb-home-profile-and-system-management
- **Notes:** Status docs.

### rb-milestones-languages-recipes-bootstrap (reprobuild-specs, ~115K tokens, 5 files)

- **Persona / rationale:** Milestone logs for Mode-3 languages, distro recipe validation, from-source DSL realignment, bootstrap, dotfiles migration.
- **Primer:** (none)
- **Seams:** rb-from-source-recipes-and-bootstrap, rb-language-conventions-and-cmake
- **Notes:** Status docs.

### rb-status-docs-misc (reprobuild+reprobuild-specs, ~103K tokens, 4 files)

- **Persona / rationale:** Follow-up status doc, LLM package milestones, spec-implementation tracker, trace-based incremental testing milestones.
- **Primer:** (none)
- **Seams:** rb-test-edges-daemons-and-resources
- **Notes:** Past campaign: whole-repo bundle ~/Documents/repomix/Reprobuild-Specs.md (2026-06-26, ~7 MB, 451 files, unfocused) - no per-topic review exists yet. Status docs; Followup-Milestones-Status.md says "IMPL-DONE (not committed)" (stale agent hand-off note).

### reprobuild-user-guide-and-agent-docs (reprobuild, ~57K tokens, 43 files)

- **Persona / rationale:** Technical writer/new-user reviewer: do the user guide, manual, language and cross-language guides, and agent intro match the specs?
- **Primer:** (none)
- **Seams:** rb-language-conventions-and-cmake, rb-workspace-and-multirepo
- **Notes:** Docs-only from the reprobuild repo (~/m/dev/reprobuild). docs/progress.md and docs/README.md are status/index docs. Primer should be the reprobuild-specs Overview/Glossary (cross-repo).

### reprobuild-implementation-notes (reprobuild, ~19K tokens, 13 files)

- **Persona / rationale:** Implementer-facing notes (bootstrap build graph, dependency collection, DSL setters audit, foreign package runtime, runtime library deps, runquota policy).
- **Primer:** (none)
- **Seams:** rb-build-engine-and-incremental-invalidation, rb-dsl-package-model-and-stdlib
- **Notes:** Implementation notes not specs; only ~20K tokens - candidate to fold into rb-dsl-package-model-and-stdlib as seam context. docs/m70-dotfiles-migration.md is an old milestone note (stale likely).

### nixos-modules-garm-runner-fleet (nixos-modules, ~38K tokens, 21 files)

- **Persona / rationale:** SRE/CI platform engineer: GARM runner fleet modules, label taxonomy, hybrid runner selection, alert routing, upstream GARM patches.
- **Primer:** nixos-modules:README.md
- **Seams:** ci-runner-fleet-and-binary-cache-deploy, vm-harness-and-multi-os-automation
- **Notes:** Only ~39K tokens; module READMEs, not formal specs; upstream-patches/\*/PR.md are upstream PR descriptions. The Nix module source itself is not included (code). No past campaign.

### nixos-modules-terraform-and-workspace-admin (nixos-modules, ~61K tokens, 14 files)

- **Persona / rationale:** Infra/IaC engineer: Terraform agent methodology, root layering, import phase, Google Workspace domains/DKIM/admin API, per-provider terraform READMEs.
- **Primer:** (none)
- **Seams:** nixos-modules-garm-runner-fleet
- **Notes:** BASELINE: past campaign ~/Documents/repomix/Terraform-Shared-Infrastructure.md (2026-06-26) covered only Terraform-Agent-Development-Methodology.md, Terraform-Testing.md, Terraform-Shared-Infrastructure.status.org + reusable workflows (.github/workflows not included here). Related infra-repo bundle: Infra-Terraform-Docs.md. ~62K tokens.

### back-office-database (metacraft-specs, ~873K tokens, 27 files)

- **Persona / rationale:** BASELINE. Greenfield PostgreSQL back-office DB design (ledger, partner finance, privacy/erasure, reliability, integration). Persona: staff database/financial-systems architect + privacy engineer.
- **Primer:** (none)
- **Seams:** partner-program, cross-product-tenancy-and-shared-database, customer-identity-sso, metacraft-api-gateway
- **Notes:** PAST CAMPAIGN BASELINE: Justfile target repomix-back-office-database (output Metacraft-Back-Office-Database-Review.md, ~450K tokens, run repeatedly). Mirrors the md/org members of REPOMIX*BACK_OFFICE_DB_ONLY + partner core that exist in this repo today; the original bundle ALSO carried non-md files (db/schema.sql, db/tests, db/harness, db/vault, readiness-*.txt, generated gate report) and files from sibling repos (metacraft-dev-guidelines policies database-design-guidelines/systems-of-record/license-signing-operations/continuous-benchmarking/documentation-conventions, codetracer-specs licensing specs + Database-Design-Audit-2026-08 + one issue, metacraft-web BackOffice-Production.milestones.org), listed as primers. NOTE ~/Documents/repomix/Metacraft-Back-Office-Database-Review.md currently begins with a Justfile excerpt, not the usual repomix header (no "## File:" lines) so the file list was reconstructed from the Justfile patterns. EXCEEDS 150K: use the bod-\_ sub-clusters for fresh rounds; generated schema-reference is derivable and could be dropped.

### bod-core-design (metacraft-specs, ~144K tokens, 5 files)

- **Persona / rationale:** Back-office DB main spec: reviewer guide, decisions D1-D26, staff console. Persona: database architect.
- **Primer:** (none)
- **Seams:** bod-schema, bod-partner-finance, bod-privacy-reliability-integration, bod-implementation-plan
- **Notes:** Sub-cluster of back-office-database.

### bod-schema (metacraft-specs, ~143K tokens, 2 files)

- **Persona / rationale:** Table-level schema and generated reference. Persona: PostgreSQL schema/constraint reviewer.
- **Primer:** infrastructure/back-office/metacraft-back-office-database.md
- **Seams:** bod-core-design, cross-product-tenancy-and-shared-database
- **Notes:** Sub-cluster. schema-reference.generated.md is generated (69K) and could be dropped to ~76K tokens. Primer is the 124K-token core spec (counted separately), so a real submission is ~267K: flag; drop the generated reference (~69K) or submit schema.md with only the decisions section of the spec.

### bod-partner-finance (metacraft-specs, ~138K tokens, 9 files)

- **Persona / rationale:** Partner commissions, settlement, ledger accounting rules in the DB. Persona: fintech/accounting-systems reviewer.
- **Primer:** (none)
- **Seams:** partner-program, bod-schema
- **Notes:** Sub-cluster; overlaps partner-program cluster.

### bod-privacy-reliability-integration (metacraft-specs, ~146K tokens, 3 files)

- **Persona / rationale:** GDPR erasure/crypto-shredding, DR/HA, outbox/inbox edges. Persona: privacy engineer + SRE.
- **Primer:** infrastructure/back-office/metacraft-back-office-database.md
- **Seams:** customer-identity-sso, metacraft-api-gateway, bod-schema
- **Notes:** Sub-cluster.

### bod-implementation-plan (metacraft-specs, ~221K tokens, 1 files)

- **Persona / rationale:** Milestone plan with generated evidence counts. Persona: delivery/QA lead.
- **Primer:** infrastructure/back-office/metacraft-back-office-database.md
- **Seams:** bod-core-design, issues-back-office
- **Notes:** Single 221K-token file: exceeds 150K and cannot be split by file; needs section-wise submission or only milestones whose status changed. Also a status doc.

### partner-program (metacraft-specs, ~121K tokens, 16 files)

- **Persona / rationale:** BASELINE-ish. Reseller/partner program: mechanics, economics, ledger, resellers, portal, runbooks, production plan. Persona: B2B partner-program/finance product reviewer.
- **Primer:** (none)
- **Seams:** bod-partner-finance, back-office-database, customer-identity-sso
- **Notes:** PAST CAMPAIGN: Justfile target repomix-partner-program; ~/Documents/repomix/Metacraft-Partner-Program.md exists. Reseller-Program.status.org is a status doc (20K).

### cross-product-tenancy-and-shared-database (metacraft-specs, ~50K tokens, 2 files)

- **Persona / rationale:** Cross-product tenant model and shared cloud DB evolution. Persona: multi-tenant SaaS architect.
- **Primer:** company/mission-and-positioning.md, company/metacraft-labs-web-site.md, infrastructure/customer-identity-sso.md, infrastructure/metacraft-api-gateway.md, infrastructure/billing-service.md
- **Seams:** back-office-database, customer-identity-sso, metacraft-api-gateway
- **Notes:** PAST CAMPAIGN definitions: Justfile targets repomix-cross-product-tenancy, repomix-shared-database, repomix-cloud-architecture (no output file found in ~/Documents/repomix). Original bundles also included infrastructure/cloud-database/{schema.sql,tests,harness} (non-md, present in repo) and context from codetracer-specs, vivafolio-specs, isonim-specs, dev-guidelines policies.

### customer-identity-sso (metacraft-specs, ~82K tokens, 3 files)

- **Persona / rationale:** Zitadel-based shared customer SSO + threat model. Persona: identity/security architect.
- **Primer:** company/mission-and-positioning.md
- **Seams:** metacraft-api-gateway, cross-product-tenancy-and-shared-database, bod-privacy-reliability-integration

### metacraft-api-gateway (metacraft-specs, ~75K tokens, 6 files)

- **Persona / rationale:** Edge gateway, tokens, CLI, licence server. Persona: API platform/security architect.
- **Primer:** infrastructure/customer-identity-sso.md
- **Seams:** customer-identity-sso, interactive-session-substrate, back-office-database, metacraft-api-milestones, metacraft-api-spikes

### metacraft-api-milestones (metacraft-specs, ~99K tokens, 1 files)

- **Persona / rationale:** Plan for the API/gateway. Persona: delivery lead.
- **Primer:** infrastructure/metacraft-api-gateway.md
- **Seams:** metacraft-api-gateway, metacraft-api-spikes
- **Notes:** Single 100K file; also a status doc.

### metacraft-api-spikes (metacraft-specs, ~71K tokens, 13 files)

- **Persona / rationale:** Per-milestone spike evidence READMEs (api-m2..m15). Persona: API reviewer checking evidence.
- **Primer:** infrastructure/metacraft-api-gateway.md
- **Seams:** metacraft-api-gateway, metacraft-api-milestones
- **Notes:** Evidence/status docs, not specs; low review value alone.

### interactive-session-substrate (metacraft-specs, ~30K tokens, 7 files)

- **Persona / rationale:** Browser/editor session substrate, suspension, reattach. Persona: realtime/web-platform architect.
- **Primer:** (none)
- **Seams:** metacraft-api-gateway, vivafolio-hosted-saas
- **Notes:** Below 30K-ish; could merge with metacraft-api-gateway.

### shared-git-service (metacraft-specs, ~39K tokens, 5 files)

- **Persona / rationale:** Shared Git service incl. encryption and storage metering. Persona: storage/security architect.
- **Primer:** infrastructure/Shared-Services-Decisions.md
- **Seams:** shared-services-platform, shared-vpn-service

### shared-vpn-service (metacraft-specs, ~42K tokens, 5 files)

- **Persona / rationale:** NetBird-based shared VPN control/data plane. Persona: network security architect.
- **Primer:** infrastructure/Shared-Services-Decisions.md
- **Seams:** shared-services-platform, shared-git-service

### shared-services-platform (metacraft-specs, ~97K tokens, 10 files)

- **Persona / rationale:** Shared-services decisions, inventory, blast radius, production plan. Persona: platform/SRE architect.
- **Primer:** (none)
- **Seams:** shared-git-service, shared-vpn-service, fleet-observability-and-cache-ops

### ci-runner-fleet-and-releases (metacraft-specs, ~146K tokens, 7 files)

- **Persona / rationale:** CI runner pools, tool release pipelines, distribution. Persona: release/CI engineer.
- **Primer:** (none)
- **Seams:** fleet-observability-and-cache-ops, repro-only-environments-and-test-amendments, issues-fleet
- **Notes:** tool-release-test-audit-2026-10-02 is a dated audit (status doc).

### fleet-observability-and-cache-ops (metacraft-specs, ~60K tokens, 5 files)

- **Persona / rationale:** Monitoring/alerting and binary-cache operations. Persona: SRE.
- **Primer:** (none)
- **Seams:** ci-runner-fleet-and-releases, infra-governance-and-terraform

### infra-governance-and-terraform (metacraft-specs, ~35K tokens, 6 files)

- **Persona / rationale:** Terraform bootstrap/migration, GitHub governance. Persona: cloud/IaC engineer.
- **Primer:** (none)
- **Seams:** fleet-observability-and-cache-ops, ci-runner-fleet-and-releases
- **Notes:** Terraform bundles for the infra repo exist in ~/Documents/repomix (Terraform-Shared-Infrastructure.md, Infra-Terraform-Docs.md): partial prior coverage, in another repo.

### repro-only-environments-and-test-amendments (metacraft-specs, ~47K tokens, 27 files)

- **Persona / rationale:** Repro-only environment campaign and per-test spec amendments. Persona: build-systems engineer.
- **Primer:** (none)
- **Seams:** ci-runner-fleet-and-releases
- **Notes:** Baseline/evidence docs are dated status records; spec/Testing/\* are 23 tiny amendment notes.

### company-and-positioning (metacraft-specs, ~20K tokens, 6 files)

- **Persona / rationale:** Mission, web-site topology, cloud credits. Persona: product/strategy reviewer.
- **Primer:** (none)
- **Seams:** cross-product-tenancy-and-shared-database
- **Notes:** Small (<30K); non-technical. Treat as primer for others.

### issues-fleet (metacraft-specs, ~109K tokens, 88 files)

- **Persona / rationale:** Open defects on CI runner fleet, macOS/Windows/Linux pools, GOSTI/libvirt, CVM.
- **Primer:** (none)
- **Seams:** ci-runner-fleet-and-releases
- **Notes:** Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-tooling-infra (metacraft-specs, ~80K tokens, 66 files)

- **Persona / rationale:** Open defects in terraform CI, cloud credentials, home/observability, misc infra.
- **Primer:** (none)
- **Seams:** infra-governance-and-terraform, fleet-observability-and-cache-ops
- **Notes:** Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-tooling-actions (metacraft-specs, ~77K tokens, 55 files)

- **Persona / rationale:** Open defects in shared actions, setup-\* actions, reprobuild rollout, hooks, release lanes.
- **Primer:** (none)
- **Seams:** ci-runner-fleet-and-releases, repro-only-environments-and-test-amendments
- **Notes:** Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-back-office (metacraft-specs, ~40K tokens, 65 files)

- **Persona / rationale:** Open defects against the back-office DB spec: use as findings baseline / do-not-rediscover list for the back-office clusters.
- **Primer:** (none)
- **Seams:** bod-core-design, bod-schema, bod-privacy-reliability-integration
- **Notes:** Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### vivafolio-protocol-and-contracts (vivafolio-specs, ~127K tokens, 31 files)

- **Persona / rationale:** Vivafolio architecture: Block Protocol embedding, app-core/LSP/viewer contracts, official blocks, dev server, contract-first migration plans. Persona: editor-extension / protocol architect.
- **Primer:** docs/current/spec/Vivafolio-Overview.md
- **Seams:** vivafolio-hosted-saas, turing-db-core
- **Notes:** Plans/\*.milestones.org are status/plan docs; docs/current/IndexingService-TableView-Integration-Review.md and VSCode-Testing-Tools.md are review/tooling notes rather than normative specs. Also supplies context for cross-product tenancy bundle (Vivafolio-Overview.md, Vivafolio-Hosted-Workspace-SaaS.md are in the tenancy-UX repomix context).

### vivafolio-hosted-saas (vivafolio-specs, ~41K tokens, 7 files)

- **Persona / rationale:** Hosted multi-tenant Git-backed workspace SaaS: backend API, live sync, teams, commercial launch. Persona: SaaS backend architect.
- **Primer:** docs/current/spec/Vivafolio-Overview.md
- **Seams:** vivafolio-protocol-and-contracts, cross-product-tenancy-and-shared-database, customer-identity-sso
- **Notes:** Below 30K tokens; could be merged with the metacraft cross-product-tenancy cluster as context. Has seam to metacraft-specs infrastructure/cross-product-tenancy-and-collaboration-ux.md.

### vivafolio-legacy-docs (vivafolio-specs, ~81K tokens, 21 files)

- **Persona / rationale:** Prototype-era (vivafolio-legacy) POC docs, E2E status logs. Persona: none; archival.
- **Primer:** (none)
- **Seams:** vivafolio-protocol-and-contracts
- **Notes:** STALE/ARCHIVAL: records the frozen vivafolio-legacy prototype (see Vivafolio-Legacy-Repository-State.md). Includes status logs (Vivafolio-E2E-Test-Status.md, Windows-Dev-Env-Status.md, LSP Integration Status.md). Not recommended for review campaigns.

### vivafolio-marketing (vivafolio-specs, ~24K tokens, 13 files)

- **Persona / rationale:** Website IA, personas, one-pagers, blind tests. Persona: product marketing.
- **Primer:** (none)
- **Seams:** (none)
- **Notes:** Non-spec marketing material; low priority.

### turing-db-core (turing-db-specs, ~8K tokens, 5 files)

- **Persona / rationale:** Turing DB incremental-computation engine API and adapter layers. Persona: incremental-computation / database-engine architect.
- **Primer:** (none)
- **Seams:** vivafolio-protocol-and-contracts, grip-specs (other fork), reprobuild (build engine)
- **Notes:** Tiny (~9K tokens): below 30K; bundle with a consumer spec (e.g. reprobuild TuringDB-Core-Extraction.md, Vivafolio-TuringDB-Integration.md) for a useful review. Plans/Turing-DB-Core.milestones.org is a plan/status doc.

### backends-js-wasm-gpu (grip-specs, ~217K tokens, 17 files)

- **Persona / rationale:** Backend engineer: JavaScript, WebAssembly and GPU/WGSL backends and host providers
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** backends-native-asm-cxx-and-registry
- **Notes:** OVERSIZE (217K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### backends-native-asm-cxx-and-registry (grip-specs, ~327K tokens, 33 files)

- **Persona / rationale:** Backend engineer: backend registry, inline assembly, C/C++/ObjC interop, assembler stress test, native publication (M42\*/M70/M71/M108)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** bootstrap-m0-runtime-and-c-backend, release-profiles-security-and-alpha-gate
- **Notes:** OVERSIZE (327K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### backends-zk-hdl-and-research (grip-specs, ~181K tokens, 16 files)

- **Persona / rationale:** Hardware/ZK expert: ZK circuit, Groth16, clocked hardware/HDL, ELF provider, research backends
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** backends-native-asm-cxx-and-registry
- **Notes:** OVERSIZE (181K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### batteries-data-web-observability (grip-specs, ~137K tokens, 23 files)

- **Persona / rationale:** Data/web/observability expert: M90 tables/DB, M91 HTTP/TLS/OAuth/PKI, M92 testing/logging/OTel/CLI config
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** hosted-reactor-network-and-concurrency
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-ecosystem-closure (grip-specs, ~196K tokens, 28 files)

- **Persona / rationale:** Ecosystem reviewer: M96 closure contracts (actors, workflows, MPI, hosted preview, platform services, M96P/M96Z)
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-ecosystem-closure-handoff, batteries-governance-and-acceptance
- **Notes:** OVERSIZE (196K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-ecosystem-closure-handoff (grip-specs, ~124K tokens, 1 files)

- **Persona / rationale:** Single file: M96-Public-API-And-Workstream-Handoff (124K); review as an index against batteries-ecosystem-closure
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-ecosystem-closure
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-governance-and-acceptance (grip-specs, ~136K tokens, 18 files)

- **Persona / rationale:** Library-programme reviewer: comprehensive batteries profile, M87 migration/authority contracts, M97 acceptance, comparison appendices
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-ecosystem-closure
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-numeric-statistical (grip-specs, ~116K tokens, 17 files)

- **Persona / rationale:** Numerics expert: M89 carriers, floats, decimal/interval, units, statistics, special functions
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-symbolic-algebra, batteries-scientific-and-ml
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-scientific-and-ml (grip-specs, ~218K tokens, 27 files)

- **Persona / rationale:** Scientific-computing/ML expert: M94 arrays, linear algebra/autodiff, ONNX/DLPack, geometry, M41 stress test, M96R-V
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-numeric-statistical, backends-js-wasm-gpu
- **Notes:** OVERSIZE (218K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-symbolic-algebra (grip-specs, ~47K tokens, 8 files)

- **Persona / rationale:** CAS expert: M93 exact algebra, rewriting, e-graphs, solver domains, M96Q
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-numeric-statistical, proof-library-and-tactics
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-text-archive-handoffs-and-corrections (grip-specs, ~160K tokens, 13 files)

- **Persona / rationale:** Library reviewer: M88 handoff, correction and amendment documents (Public-API handoff, closed profiles/test cases)
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-text-document-archive
- **Notes:** OVERSIZE (160K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-text-document-archive (grip-specs, ~148K tokens, 8 files)

- **Persona / rationale:** Text/archive library expert: M88 package contract, operational semantics, regex/parser/compression/ZIP
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-text-archive-handoffs-and-corrections
- **Notes:** Primer ~27K tokens (not in est_tokens).

### batteries-ui-visualization-notebooks (grip-specs, ~112K tokens, 16 files)

- **Persona / rationale:** UI/visualization expert: M95 + M96W-Y + M109 typed pug UI, rendering, notebooks
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** batteries-scientific-and-ml
- **Notes:** Primer ~27K tokens (not in est_tokens).

### bootstrap-m0-runtime-and-c-backend (grip-specs, ~162K tokens, 23 files)

- **Persona / rationale:** Bootstrap/CTFE and C-family backend engineer: bootstrap contracts, POSIX runtime, ELF/object identity, M0 C backend
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** parser-and-lexical-frontier, backends-native-asm-cxx-and-registry
- **Notes:** OVERSIZE (162K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### certified-core-proofs-and-verification (grip-specs, ~201K tokens, 37 files)

- **Persona / rationale:** Proof-assistant/type-theory expert: trusted core, certificates, inductives, certified compiler architecture, verified pipeline M100-M105
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md, Trusted-Core.md
- **Seams:** proof-library-and-tactics, m0-compiler-pipeline-contracts
- **Notes:** OVERSIZE (201K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~44K tokens (not in est_tokens).

### codetracer-vivafolio-hcr-integrations (grip-specs, ~79K tokens, 9 files)

- **Persona / rationale:** Tooling integrator: CodeTracer trace metadata, Vivafolio bootstrap, HCR reporting and versioned state migration (M28-M30, M114)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** test-graph-and-reprobuild-integration
- **Notes:** Primer ~26K tokens (not in est_tokens).

### compiler-ir-queries-and-server (grip-specs, ~283K tokens, 35 files)

- **Persona / rationale:** Compiler architect: IR layers, demand-driven query graph, semantic linking, stable identity, compiler server, LSP (M36/M56/M57)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** m0-compiler-pipeline-contracts, language-semantics-memory-and-concurrency, production-tooling
- **Notes:** OVERSIZE (283K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### conformance-claims-and-registries (grip-specs, ~312K tokens, 28 files)

- **Persona / rationale:** Conformance auditor: M49 claim/example/trust-policy registries and shard alignment reviews (mostly generated registries)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** conformance-coverage-and-whole-surface-census
- **Notes:** Mostly generated org registries (M49-Claim-Registry-A..F); poor reviewer value per token; consider sampling. OVERSIZE (312K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### conformance-coverage-and-whole-surface-census (grip-specs, ~129K tokens, 15 files)

- **Persona / rationale:** Conformance auditor: M49T coverage enforcement, M49W whole-surface census, feature-census docs
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** conformance-claims-and-registries
- **Notes:** Primer ~26K tokens (not in est_tokens).

### hosted-platform-and-stdlib-core (grip-specs, ~188K tokens, 31 files)

- **Persona / rationale:** Stdlib/OS-platform expert: stdlib core carriers, hosted platform base (paths, process, streams, heap), serialization, native libs/plugins, Windows (M69/M79/M82/M84-M86)
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** hosted-reactor-network-and-concurrency, turingdb-memwalk-and-serialization
- **Notes:** OVERSIZE (188K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### hosted-reactor-network-and-concurrency (grip-specs, ~213K tokens, 16 files)

- **Persona / rationale:** Systems runtime expert: native concurrency, POSIX sync, reactor, DNS/TLS/HTTP client, bytestreams (M80/M81)
- **Primer:** Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- **Seams:** hosted-platform-and-stdlib-core, language-semantics-memory-and-concurrency
- **Notes:** OVERSIZE (213K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### implementation-governance-and-roadmap (grip-specs, ~290K tokens, 34 files)

- **Persona / rationale:** Programme reviewer: roadmap, milestone governance, ratchets, evidence playbooks, test-catalog/plan docs, repository layout; mostly process, low design depth
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** performance-audits, conformance-claims-and-registries
- **Notes:** Process/status docs, not design specs. Status-And-Roadmap.md says "initial specification seed" and may be stale vs 98+ milestones. OVERSIZE (290K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### language-semantics-memory-and-concurrency (grip-specs, ~192K tokens, 38 files)

- **Persona / rationale:** PL semantics expert: ownership, pointers, constructors, errors/effects, async/atomics, protocols and typestate, abstract machine contracts M35/M38/M59-M65
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** certified-core-proofs-and-verification, hosted-reactor-network-and-concurrency
- **Notes:** OVERSIZE (192K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### language-surface-and-grammar (grip-specs, ~293K tokens, 58 files)

- **Persona / rationale:** Language designer: surface syntax, grammar, macros/staging, CLI & homepage examples; normative surface profiles
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** parser-and-lexical-frontier, language-semantics-memory-and-concurrency, compiler-ir-queries-and-server
- **Notes:** Includes CLI/\*.md and examples/home-page. Contains many "Planned normative" statuses: not implemented. OVERSIZE (293K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### m0-compiler-pipeline-contracts (grip-specs, ~118K tokens, 20 files)

- **Persona / rationale:** Compiler implementer: M0 body-pipeline, FlowIR, surface-to-core, compiler-server and LSP implementation contracts
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** compiler-ir-queries-and-server, certified-core-proofs-and-verification
- **Notes:** Primer ~26K tokens (not in est_tokens).

### package-graph-and-reprobuild-distribution (grip-specs, ~184K tokens, 29 files)

- **Persona / rationale:** Package/supply-chain expert: package graph, conflict policy, interchange contracts, SPDX distribution, live Reprobuild workflow (M43/M43B/M50/M83)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** test-graph-and-reprobuild-integration, production-tooling
- **Notes:** OVERSIZE (184K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### parser-and-lexical-frontier (grip-specs, ~146K tokens, 21 files)

- **Persona / rationale:** Parser/lexer engineer: lexical, Unicode, literal, full-surface parser frontier and expanded-surface milestones (M34/M58/M58W)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** language-surface-and-grammar, bootstrap-m0-runtime-and-c-backend
- **Notes:** Primer ~26K tokens (not in est_tokens).

### performance-audits (grip-specs, ~147K tokens, 22 files)

- **Persona / rationale:** Performance reviewer: M33P/M43P/M55P/M72P audit contracts, sealed capture and work-packet protocols
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** vertical-slice-acceptance-and-benchmarks, release-profiles-security-and-alpha-gate
- **Notes:** Process-heavy audit contracts. Primer ~26K tokens (not in est_tokens).

### production-tooling (grip-specs, ~123K tokens, 13 files)

- **Persona / rationale:** Developer-tooling expert: extension host, check/SARIF, docs rendering, review projection, tooling integration (M51/M72)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** compiler-ir-queries-and-server, package-graph-and-reprobuild-distribution
- **Notes:** Primer ~26K tokens (not in est_tokens).

### proof-library-and-tactics (grip-specs, ~170K tokens, 30 files)

- **Persona / rationale:** Formal-methods expert: tactics, proof library substrate, SMT/VCG, refinements and cost models (M31/M39/M40/M67/M68)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** certified-core-proofs-and-verification
- **Notes:** OVERSIZE (170K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### release-profiles-security-and-alpha-gate (grip-specs, ~252K tokens, 23 files)

- **Persona / rationale:** Release/security engineer: backend release profiles, security/sandbox profiles, public-alpha gate, four-system portability (M52-M55)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** backends-native-asm-cxx-and-registry, performance-audits
- **Notes:** OVERSIZE (252K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### self-hosting-stdlib-and-bootstrap-closure (grip-specs, ~90K tokens, 15 files)

- **Persona / rationale:** Self-hosting engineer: stdlib foundation, seed-built compiler, bootstrap fixpoint (M48/M73/M74)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** translation-corpus-and-differential-probes, hosted-platform-and-stdlib-core
- **Notes:** Primer ~26K tokens (not in est_tokens).

### test-graph-and-reprobuild-integration (grip-specs, ~146K tokens, 12 files)

- **Persona / rationale:** Build-system integrator: test graph, observation wire profile, Reprobuild consumer contracts (M26/M27)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** package-graph-and-reprobuild-distribution, codetracer-vivafolio-hcr-integrations
- **Notes:** Primer ~26K tokens (not in est_tokens).

### translation-corpus-and-differential-probes (grip-specs, ~161K tokens, 20 files)

- **Persona / rationale:** Migration engineer: adaptation control plane, bootstrap translation, workspace analysis, differential probes (M44-M47)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** self-hosting-stdlib-and-bootstrap-closure
- **Notes:** OVERSIZE (161K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### turingdb-memwalk-and-serialization (grip-specs, ~53K tokens, 15 files)

- **Persona / rationale:** Storage/serialization expert: TuringDB core, MemWalk encoding/hashing, RMDF wire, persistent store
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** compiler-ir-queries-and-server
- **Notes:** Primer ~26K tokens (not in est_tokens).

### vertical-slice-acceptance-and-benchmarks (grip-specs, ~102K tokens, 11 files)

- **Persona / rationale:** Release/perf engineer: vertical-slice benchmark harness and toy-subset/safe-systems acceptance (M32/M33/M33S)
- **Primer:** Language-Overview.md, Glossary.md, Compiler-Architecture.md
- **Seams:** performance-audits, test-graph-and-reprobuild-integration
- **Notes:** Primer ~26K tokens (not in est_tokens).

### process-and-status-docs (ing3-specs, ~35K tokens, 10 files)

- **Persona / rationale:** Misc process/status docs and agent instruction files.
- **Primer:** (none)
- **Seams:** (none)
- **Notes:** NOT SPEC (agent instructions, CI stabilization notes, grant status). Exclude.

### mcp-embed-sdk-integrations (ing3-specs, ~55K tokens, 10 files)

- **Persona / rationale:** MCP server, embed SDK, shell, video capture, GuiAssert.
- **Primer:** Glossary.md
- **Seams:** gui-planned-features

### back-office-database-audit (ing3-specs, ~25K tokens, 4 files)

- **Persona / rationale:** Back-office database design and audit, billing service status.
- **Primer:** Glossary.md
- **Seams:** identity-and-licensing, isonim-platform
- **Notes:** PAST REVIEW BASELINE: ~/Documents/repomix/Metacraft-Back-Office-Database-Review.md (bundle contains Front-Ends/IsoNim/metacraft-billing-service.status.org). Small (<30K): consider pairing with isonim-platform. [FLAG <30K]

### architecture-and-conventions (ing3-specs, ~125K tokens, 34 files)

- **Persona / rationale:** Cross-cutting architecture, conventions, CLI, glossary, repo requirements. Also a candidate primer set.
- **Primer:** (none)
- **Seams:** all
- **Notes:** Glossary/Component-Architecture/Documentation-Conventions are primers rather than review targets.

### codetracer-ci (ing3-specs, ~147K tokens, 13 files)

- **Persona / rationale:** CodeTracer CI/cluster architecture: backend abstractions, storage, ledger, replay flow.
- **Primer:** Glossary.md
- **Seams:** artifact-store-sharing, launcher-and-packaging
- **Notes:** 147.5K near cap; ~100K is milestone material.

### recording-refactorings-and-type-contracts (ing3-specs, ~127K tokens, 11 files)

- **Persona / rationale:** Language/recording type split, identifier migration, naming alignment, type contracts.
- **Primer:** Glossary.md
- **Seams:** language-recorders, mcr-cli-and-interfaces
- **Notes:** Refactoring-Plans/Recording-Identifier-Migration.status.org 36K is a status log.

### identity-and-licensing (ing3-specs, ~87K tokens, 7 files)

- **Persona / rationale:** Identity + licensing: one account across products, EULA, enterprise licensing, on-prem server.
- **Primer:** Glossary.md
- **Seams:** noir-studio, blocktracer-product-frontend, back-office-database-audit
- **Notes:** PAST REVIEW BASELINE: ~/Documents/repomix/CodeTracer-Identity.md (98KB, ~25K tokens; repomix-identity).

### mcr-core-architecture-plans-status (ing3-specs, ~99K tokens, 22 files)

- **Persona / rationale:** Status/plan docs for MCR subsystems plus replay-determinism status; progress audit rather than design.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Status docs (\*.status.org / Spec-Gaps-Audit); stale-prone; not design specs.

### native-backend-and-hcr (ing3-specs, ~132K tokens, 21 files)

- **Persona / rationale:** Native recorder and hot-code-reloading architect: native backend architecture, target recognition, mixed-trace, HCR.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture, ctfs-trace-format, language-recorders

### native-backend-and-hcr-plans-status (ing3-specs, ~102K tokens, 8 files)

- **Persona / rationale:** Native-Target-Recognition milestones, HCR streaming, Pxor bugs, etc.
- **Primer:** Glossary.md
- **Seams:** native-backend-and-hcr
- **Notes:** Plan/status material.

### blocktracer-product-frontend (ing3-specs, ~84K tokens, 12 files)

- **Persona / rationale:** Product/frontend reviewer for BlockTracer (PRD, pages, design system, static site, SEO).
- **Primer:** Glossary.md, BlockTracer/BlockTracer-Overview.md
- **Seams:** blocktracer-pipeline-security-deploy, noir-studio, identity-and-licensing
- **Notes:** PAST REVIEW BASELINE: ~/Documents/repomix/BlockTracer-Review.md (1.9MB, ~480K tokens, 79 files; Justfile repomix-blocktracer(-specs/-plan/-deep) already splits specs, plan, deep). The 2026-09 branch is ing3-refusal-semantics adding refusalReason.

### blocktracer-plan (ing3-specs, ~101K tokens, 3 files)

- **Persona / rationale:** BlockTracer milestones and visual design plan.
- **Primer:** Glossary.md, BlockTracer/BlockTracer-Overview.md
- **Seams:** blocktracer-product-frontend
- **Notes:** Plan docs (BlockTracer.milestones.org 70K); Justfile repomix-blocktracer-plan baseline.

### blocktracer-pipeline-security-deploy (ing3-specs, ~123K tokens, 12 files)

- **Persona / rationale:** Chain ingestion, trace pipeline, threat model, deployment: data/security engineer.
- **Primer:** Glossary.md, BlockTracer/BlockTracer-Overview.md
- **Seams:** blocktracer-product-frontend, ctfs-trace-format, aztec-avm-and-noir-recorder-specs
- **Notes:** Baseline as for blocktracer-product-frontend. 124K.

### language-recorders (ing3-specs, ~65K tokens, 13 files)

- **Persona / rationale:** Non-MCR language recorders (GDScript, JS, shell, WASM, PHP, BEAM...).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** native-backend-and-hcr, smart-contract-recorders-a

### language-recorders-plans-status (ing3-specs, ~111K tokens, 5 files)

- **Persona / rationale:** Language recorder milestones/status (GDScript milestones 67K, BEAM 32K).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** language-recorders
- **Notes:** Plan/status.

### deepreview-spec (ing3-specs, ~73K tokens, 9 files)

- **Persona / rationale:** DeepReview code-review product spec: API, file format, extension, data collection.
- **Primer:** Glossary.md
- **Seams:** deepreview-plan-review-and-diff, deepreview-plan-gui-agentic, gui-panes-layout-keyboard-etc

### deepreview-plan-gui-agentic (ing3-specs, ~96K tokens, 4 files)

- **Persona / rationale:** DeepReview GUI, agent activity panel, agentic integration, status.
- **Primer:** Glossary.md
- **Seams:** deepreview-spec
- **Notes:** Milestone/status docs; DeepReview.status.org is a status doc.

### deepreview-plan-review-and-diff (ing3-specs, ~100K tokens, 3 files)

- **Persona / rationale:** Review-command, unified diff and forge sharing plans.
- **Primer:** Glossary.md
- **Seams:** deepreview-spec, artifact-store-sharing
- **Notes:** Milestone docs.

### isonim-core-and-tui (ing3-specs, ~141K tokens, 28 files)

- **Persona / rationale:** IsoNim UI framework core, HMR, TUI, platform targets, front-ends overview.
- **Primer:** Glossary.md, Front-Ends/Front-Ends-Overview.md
- **Seams:** isonim-editor, isonim-platform, gui-panes-layout-keyboard-etc
- **Notes:** 146K near cap; many \*.status.md logs.

### isonim-editor (ing3-specs, ~60K tokens, 2 files)

- **Persona / rationale:** IsoNim editor spec (isonim-editor.md 57K) + editor chrome/preview/transport milestones.
- **Primer:** Glossary.md
- **Seams:** isonim-core-and-tui, isonim-platform

### isonim-editor-plans-status (ing3-specs, ~108K tokens, 13 files)

- **Persona / rationale:** Editor milestones, async demo, design-review database.
- **Primer:** Glossary.md
- **Seams:** isonim-editor
- **Notes:** Plan/status material.

### isonim-platform (ing3-specs, ~136K tokens, 13 files)

- **Persona / rationale:** IsoNim hosting platform: multi-tenancy, data protection, nix infra, paas parity, billing, nginx, website.
- **Primer:** Glossary.md
- **Seams:** back-office-database-audit, isonim-core-and-tui, identity-and-licensing

### value-origin-spec (ing3-specs, ~95K tokens, 7 files)

- **Persona / rationale:** Value-origin tracking spec and closure/audit docs.
- **Primer:** Glossary.md, GUI/GUI-Overview.md
- **Seams:** gui-panes-layout-keyboard-etc, mcr-core-architecture

### mcr-visual-replay-spec (ing3-specs, ~62K tokens, 7 files)

- **Persona / rationale:** Visual replay (GPU/graphics capture) spec across MCR, GUI and CTFS streams.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md, Trace-Files/Trace-Files-Overview.md
- **Seams:** ctfs-trace-format, gui-panes-layout-keyboard-etc

### marketing-and-website-nonspec (ing3-specs, ~91K tokens, 22 files)

- **Persona / rationale:** Marketing and website docs.
- **Primer:** (none)
- **Seams:** (none)
- **Notes:** NOT SPEC: marketing copy/screencast plans; exclude from design review.

### nim-compiler-tooling (ing3-specs, ~70K tokens, 7 files)

- **Persona / rationale:** Nim compiler patches/versions, Pxor bugs, upstream bug reports.
- **Primer:** Glossary.md
- **Seams:** test-runner-framework

### observability-platform-spec (ing3-specs, ~47K tokens, 8 files)

- **Persona / rationale:** Observability platform and Homeostate design + docs.
- **Primer:** Glossary.md
- **Seams:** observability-platform-plan, codetracer-ci

### observability-platform-plan (ing3-specs, ~116K tokens, 2 files)

- **Persona / rationale:** Observability platform milestones (111K single file) and self-healing plan.
- **Primer:** Glossary.md
- **Seams:** observability-platform-spec
- **Notes:** Plan docs.

### gui-planned-features (ing3-specs, ~79K tokens, 9 files)

- **Persona / rationale:** Planned GUI features: auto-hide panes, build output, edit toolbar, request panel, collaborative sessions.
- **Primer:** Glossary.md, GUI/GUI-Overview.md
- **Seams:** gui-panes-layout-keyboard-etc, codetracer-ci

### gui-planned-features-plans-status (ing3-specs, ~147K tokens, 11 files)

- **Persona / rationale:** Status/milestones of planned GUI features.
- **Primer:** Glossary.md
- **Seams:** gui-planned-features
- **Notes:** 147K; status docs (GUI-Test-Stabilization-2026-05.status.org, Column-Aware-Navigation.status.org etc.), likely stale.

### aztec-avm-and-noir-recorder-specs (ing3-specs, ~104K tokens, 14 files)

- **Persona / rationale:** Aztec AVM runtime spec, live chain replay, grant status, upstream bug notes.
- **Primer:** Glossary.md
- **Seams:** noir-studio, blocktracer-pipeline-security-deploy, smart-contract-recorders-b
- **Notes:** upstream-bugs/\*/ISSUE.md are bug reports, not specs; Aztec-Grant-Status is a status doc.

### launcher-and-packaging (ing3-specs, ~109K tokens, 28 files)

- **Persona / rationale:** CodeTracer launcher spec, packaging runbooks, release stabilization, Windows tooling.
- **Primer:** Glossary.md
- **Seams:** native-backend-and-hcr, codetracer-ci
- **Notes:** runbooks/packaging/\* are operational runbooks, not specs.

### launcher-and-packaging-plans-status (ing3-specs, ~114K tokens, 4 files)

- **Persona / rationale:** Launcher status, recorder compatibility test milestones.
- **Primer:** Glossary.md
- **Seams:** launcher-and-packaging
- **Notes:** Launcher.status.org and Launcher-Recorder-Compatibility-Tests.milestones.org are plan/status.

### test-runner-framework (ing3-specs, ~149K tokens, 6 files)

- **Persona / rationale:** Nim parallel test framework and test-runner plans.
- **Primer:** Glossary.md
- **Seams:** testing-strategy, nim-compiler-tooling
- **Notes:** 149.5K at cap; ~110K is milestones.

### noir-studio (ing3-specs, ~117K tokens, 4 files)

- **Persona / rationale:** Noir Studio web product: spec, plan, Verno integration + survey.
- **Primer:** Glossary.md
- **Seams:** blocktracer-product-frontend, identity-and-licensing, aztec-avm-and-noir-recorder-specs
- **Notes:** PAST REVIEW BASELINE: ~/Documents/repomix/Noir-Studio-Review.md (1.29MB, 45 files). Family bundle: CodeTracer-Noir-Web-Tools.md (2.2MB).

### smart-contract-recorders-a (ing3-specs, ~148K tokens, 10 files)

- **Persona / rationale:** Smart-contract recorder status docs (Aiken, Cadence, Cairo, Circom, EVM, Leo) + overview/architecture guide.
- **Primer:** Glossary.md
- **Seams:** smart-contract-recorders-b
- **Notes:** 148K near cap; mostly \*.status.org progress logs. Overview+Recorder-Architecture-Guide is also a primer for the BlockTracer bundle.

### smart-contract-recorders-b (ing3-specs, ~116K tokens, 10 files)

- **Persona / rationale:** Smart-contract recorder status docs (Miden, Move, PolkaVM, Solana, Sway, Tolk).
- **Primer:** Glossary.md, Planned-Features/Smart-Contract-Languages/Overview.md
- **Seams:** smart-contract-recorders-a
- **Notes:** Mostly status logs.

### value-origin-milestones-oversize (ing3-specs, ~382K tokens, 1 files)

- **Persona / rationale:** Value-Origin-Tracking.milestones.org.
- **Primer:** Glossary.md
- **Seams:** value-origin-spec
- **Notes:** OVERSIZE: single 382K-token milestones file.

### aztec-avm-milestones-oversize (ing3-specs, ~437K tokens, 1 files)

- **Persona / rationale:** Aztec AVM runtime milestones.
- **Primer:** Glossary.md
- **Seams:** aztec-avm-and-noir-recorder-specs
- **Notes:** OVERSIZE: single 437K-token milestones file; plan log, not reviewable as spec.

### browser-replay-and-web (ing3-specs, ~37K tokens, 3 files)

- **Persona / rationale:** Browser replay architecture and status.
- **Primer:** Glossary.md
- **Seams:** mcr-visual-replay-spec, blocktracer-pipeline-security-deploy

### ctfs-evolution-plans (ing3-specs, ~100K tokens, 8 files)

- **Persona / rationale:** CTFS lazy-seekable coverage, format evolution milestones, status.
- **Primer:** Glossary.md, Trace-Files/Trace-Files-Overview.md
- **Seams:** ctfs-trace-format
- **Notes:** Milestone material.

### mcr-emulator-contracts-and-perf (ing3-specs, ~114K tokens, 9 files)

- **Persona / rationale:** Emulator replay contracts, Android STK, emulator perf, spec-conformance audits.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-emulator-architecture-oversize, mcr-windows-port, mcr-macos-port

### mcr-emulator-contracts-and-perf-plans-status (ing3-specs, ~51K tokens, 3 files)

- **Persona / rationale:** Emulator perf milestones and audits.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-emulator-contracts-and-perf

### mcr-async-signal-delivery (ing3-specs, ~151K tokens, 2 files)

- **Persona / rationale:** Signal/async delivery semantics expert: the spec plus its design study.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-address-and-bootstrap-determinism, mcr-hooking-and-interposition
- **Notes:** 151K, at the cap: Async-Signal-Delivery.md alone is 102K. Submit as is or split study from spec. [FLAG >150K]

### mcr-hooking-and-interposition (ing3-specs, ~124K tokens, 9 files)

- **Persona / rationale:** Hooking/interposition engineer: hook patterns and writing guide, bootstrap coverage, diagnostics guides.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-stage0-design-and-audits, mcr-windows-port, mcr-core-architecture

### mcr-hooking-and-interposition-plans-status (ing3-specs, ~144K tokens, 5 files)

- **Persona / rationale:** Hook coverage status and multi-mechanism hooking milestones.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-hooking-and-interposition
- **Notes:** 145K near cap. Early-Bootstrap-Hook-Coverage.status.md alone 58K is a running log, not a spec.

### mcr-stage0-landing-logs (ing3-specs, ~762K tokens, 134 files)

- **Persona / rationale:** Historical per-landing logs (MW88/MW91/SBI/NextLayer diagnoses).
- **Primer:** (none)
- **Seams:** mcr-stage0-design-and-audits
- **Notes:** NOT SPEC: ~762K tokens, 134 files of landing notes / diagnoses. Exclude from review campaigns; only cite individually. Possibly stale/superseded by Stage0 design docs.

### mcr-emulator-architecture-oversize (ing3-specs, ~216K tokens, 1 files)

- **Persona / rationale:** Emulator architect: one monolithic 216K-token architecture doc.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-emulator-contracts-and-perf
- **Notes:** OVERSIZE (216K, single file). Needs splitting by section by hand (spec change) before it can be reviewed; or submit alone with no primers to a long-context model.

### mcr-visual-replay-milestones (ing3-specs, ~129K tokens, 3 files)

- **Persona / rationale:** Visual replay milestones/validation plan (130K).
- **Primer:** Glossary.md
- **Seams:** mcr-visual-replay-spec
- **Notes:** Plan docs, not spec; review only vs the spec cluster.

### artifact-store-sharing (ing3-specs, ~51K tokens, 2 files)

- **Persona / rationale:** Artifact store and sharing service.
- **Primer:** Glossary.md
- **Seams:** deepreview-plan-review-and-diff, codetracer-ci

### testing-strategy (ing3-specs, ~104K tokens, 19 files)

- **Persona / rationale:** Testing guidelines, catalogs, platform matrix, performance targets.
- **Primer:** Glossary.md
- **Seams:** testing-audits-and-known-failures, gui-viewmodel-and-testing

### testing-audits-and-known-failures (ing3-specs, ~71K tokens, 8 files)

- **Persona / rationale:** Dated audits, known failures, baseline status.
- **Primer:** Glossary.md
- **Seams:** testing-strategy
- **Notes:** Dated audits (2026-07/08) and Known-Test-Failures: point-in-time status docs, probably stale.

### mcr-address-and-bootstrap-determinism (ing3-specs, ~153K tokens, 10 files)

- **Persona / rationale:** Deterministic-replay expert (OS address choice, bootstrap, heap, JIT, scheduler).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-cross-task-and-runtime-replay, mcr-hooking-and-interposition, mcr-emulator-contracts-and-perf
- **Notes:** [FLAG >150K]

### mcr-stage0-design-and-audits (ing3-specs, ~44K tokens, 3 files)

- **Persona / rationale:** Stage-0 injector design: rationale, expansion plan, single-buffer invariant, platform audits.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-hooking-and-interposition, mcr-windows-port, mcr-macos-port
- **Notes:** Companion to mcr-stage0-landing-logs; the design docs only.

### mcr-windows-port (ing3-specs, ~153K tokens, 8 files)

- **Persona / rationale:** Windows platform engineer: CLR integration spec, internals, RR-pattern bootstrap, Windows replay contract.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-hooking-and-interposition, mcr-stage0-design-and-audits, mcr-emulator-contracts-and-perf
- **Notes:** 153K: marginally over. Includes the 73K CLR recon doc (research log). [FLAG >150K]

### mcr-macos-port (ing3-specs, ~44K tokens, 3 files)

- **Persona / rationale:** macOS platform engineer: replay symmetry options, Stage0 inject, replay contract, macOS audit.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-windows-port, mcr-hooking-and-interposition

### mcr-core-architecture (ing3-specs, ~151K tokens, 7 files)

- **Persona / rationale:** MCR recorder architect: the core design of the Multi-Core Recorder (invariants, data model, algorithms, status docs for subsystems).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-cli-and-interfaces, mcr-address-and-bootstrap-determinism, mcr-hooking-and-interposition, ctfs-trace-format
- **Notes:** PAST REVIEW BASELINE: ~/Documents/repomix/Multi-Core-Recorder.md (Justfile repomix-mcr = MCR/\*\* + overview + RR + CTFS format + Streaming-Zstd + Glossary; ~136K tokens, 24 files). Borderline 150K. [FLAG >150K]

### mcr-cli-and-interfaces (ing3-specs, ~102K tokens, 32 files)

- **Persona / rationale:** MCR/CLI interface reviewer: ct-mcr CLI pages, RPC, library APIs, stream protocol, portable trace format.
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture, ctfs-trace-format

### gui-viewmodel-and-testing (ing3-specs, ~58K tokens, 8 files)

- **Persona / rationale:** ViewModel architecture, UI/WDIO test catalogs.
- **Primer:** Glossary.md, GUI/GUI-Overview.md
- **Seams:** gui-panes-layout-keyboard-etc, testing-strategy

### gui-panes-layout-keyboard-etc (ing3-specs, ~124K tokens, 24 files)

- **Persona / rationale:** GUI specs: panes, layout, keyboard, omnibox, debugging controls, ViewModel architecture/testing. (merged gui-spec-core).
- **Primer:** Glossary.md, GUI/GUI-Overview.md
- **Seams:** value-origin-spec, mcr-visual-replay-spec, isonim-core-and-tui

### ctfs-reader-streams-and-refactors (ing3-specs, ~85K tokens, 9 files)

- **Persona / rationale:** Seek-based reader, span/request streams, file-backed replay, zstd, trace filters.
- **Primer:** Glossary.md, Trace-Files/Trace-Files-Overview.md
- **Seams:** ctfs-trace-format, blocktracer-pipeline-security-deploy
- **Notes:** Matches Justfile target repomix-codetracer-algorithms (partially; some files listed there e.g. Trace-Files/MCR-Event-Log-Stream exist).

### ctfs-trace-format (ing3-specs, ~101K tokens, 12 files)

- **Persona / rationale:** CTFS binary trace format designer: format, event types, candidates, migration.
- **Primer:** Glossary.md, Trace-Files/Trace-Files-Overview.md
- **Seams:** ctfs-reader-streams-and-refactors, mcr-cli-and-interfaces, blocktracer-pipeline-security-deploy
- **Notes:** Part of the MCR baseline bundle (CTFS-Binary-Format) and the Algorithms repomix target.

### isonim-editor-status (ing3-specs, ~89K tokens, 1 files)

- **Persona / rationale:** isonim-editor.status.org running log (89K).
- **Primer:** (none)
- **Seams:** isonim-editor
- **Notes:** Status log, not spec.

### isonim-render-stream-status (ing3-specs, ~103K tokens, 1 files)

- **Persona / rationale:** isonim-render-stream.status.org running log (103K).
- **Primer:** (none)
- **Seams:** isonim-core-and-tui
- **Notes:** Status log, not spec.

### isonim-tui-milestones (ing3-specs, ~74K tokens, 1 files)

- **Persona / rationale:** isonim-tui.milestones.org (75K).
- **Primer:** Glossary.md
- **Seams:** isonim-core-and-tui
- **Notes:** Milestones.

### mcr-windows-clr-milestones-oversize (ing3-specs, ~163K tokens, 1 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-windows-cascade-inline-milestones (ing3-specs, ~58K tokens, 4 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs.

### mcr-windows-ctmcr-port-milestones-oversize (ing3-specs, ~268K tokens, 1 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-planned-work-milestones-misc (ing3-specs, ~151K tokens, 11 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-stage0-and-platform-milestones-oversize (ing3-specs, ~170K tokens, 7 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-emulator-target-architecture-milestones-oversize (ing3-specs, ~262K tokens, 1 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-hardware-trace-oracle-milestones (ing3-specs, ~73K tokens, 2 files)

- **Persona / rationale:** MCR implementation plan / milestones (not normative spec).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-core-architecture
- **Notes:** Milestone/plan material; low review value vs specs.

### mcr-cross-task-and-runtime-replay (ing3-specs, ~104K tokens, 17 files)

- **Persona / rationale:** Runtime/scheduler-specific replay (Go, cross-task atomics, omniscient DB algorithms, cooperative/mobile).
- **Primer:** Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- **Seams:** mcr-address-and-bootstrap-determinism, mcr-core-architecture

## Unclustered files

- **?**: 4 files - AGENTS.md: agent boilerplate; .agents/AGENTS.md: agent boilerplate duplicate; .github/copilot-instructions.md: agent boilerplate duplicate; issues/README.md: folder README
- **?**: 3 files - vivafolio-specs AGENTS.md boilerplate. ALL vivafolio-docs files (only at ~/metacraft/vivafolio-docs, 59 files) are an older pre-rename copy of vivafolio-specs: identical except docs/current/spec/{Vivafolio-Core-Libraries,Vivafolio-Hosted-Workspace-SaaS,Vivafolio-Overview}.md (older versions), lacks Vivafolio-GRIP-Scientific-Computing.md, Marketing/, docs of .agents; stale duplicate, skipped.
- **?**: 2 files - agent boilerplate
- **grip-specs**: 256 files - Leftovers with reasons per group in "groups".
- **?**: 0 files - None: every one of the 777 md/org files is assigned. Not spec: marketing-and-website-nonspec, process-and-status-docs, mcr-stage0-landing-logs, upstream-bugs ISSUE.md, runbooks/packaging.
- **nixos-modules**: 3 files - README/git-hooks/AGENTS: repo meta, not specs
- **reprobuild**: 98 files - READMEs of libs/examples/tests/fixtures, agent instructions, benchmark reports: code-adjacent, tiny, not reviewable specs (references/\*\* vendored upstream docs skipped entirely)
- **runquota**: 54 files - libs/tests/benchmarks READMEs and AGENTS: code-adjacent; docs/book-isonim is a user book (~20K) not a spec

---

# Appendix: per-repo fragment notes (from the partitioning passes)

## grip-specs

# grip-specs clusters (fragment)

Source: ~/m/dev/grip-specs (git, HEAD 2026-08-01). 1036 md/org files, ~14.3M tokens: ~6.1M tokens normative root specs (762 files), 6.5M milestones, 1.5M test-catalog corpora. Far beyond one reviewable bundle; 35 spec clusters proposed (more than the ~25 target because even so most exceed 150K; breadth/battery clusters are lower priority).

Baseline: no focused review campaign found. Justfile has a single `repomix` snapshot target (~/Documents/repomix/GRIP-Specs.md, 3.9MB ~ 970K tokens, Jun 2026, whole-repo, includes `repomix_extra_files` from turing-db-specs, grip-stdlib-research, vivafolio-specs). Treat as unreviewed.

| cluster                                         | files | est tokens | flag     |
| ----------------------------------------------- | ----: | ---------: | -------- |
| \_unclustered                                   |   256 |  8,154,412 |          |
| backends-native-asm-cxx-and-registry            |    33 |    327,869 | OVERSIZE |
| conformance-claims-and-registries               |    28 |    312,482 | OVERSIZE |
| language-surface-and-grammar                    |    58 |    293,271 | OVERSIZE |
| implementation-governance-and-roadmap           |    34 |    290,762 | OVERSIZE |
| compiler-ir-queries-and-server                  |    35 |    283,326 | OVERSIZE |
| release-profiles-security-and-alpha-gate        |    23 |    252,444 | OVERSIZE |
| batteries-scientific-and-ml                     |    27 |    218,443 | OVERSIZE |
| backends-js-wasm-gpu                            |    17 |    217,034 | OVERSIZE |
| hosted-reactor-network-and-concurrency          |    16 |    213,332 | OVERSIZE |
| certified-core-proofs-and-verification          |    37 |    201,679 | OVERSIZE |
| batteries-ecosystem-closure                     |    28 |    196,755 | OVERSIZE |
| language-semantics-memory-and-concurrency       |    38 |    192,655 | OVERSIZE |
| hosted-platform-and-stdlib-core                 |    31 |    188,890 | OVERSIZE |
| package-graph-and-reprobuild-distribution       |    29 |    184,210 | OVERSIZE |
| backends-zk-hdl-and-research                    |    16 |    181,248 | OVERSIZE |
| proof-library-and-tactics                       |    30 |    170,256 | OVERSIZE |
| bootstrap-m0-runtime-and-c-backend              |    23 |    162,709 | OVERSIZE |
| translation-corpus-and-differential-probes      |    20 |    161,854 | OVERSIZE |
| batteries-text-archive-handoffs-and-corrections |    13 |    160,706 | OVERSIZE |
| batteries-text-document-archive                 |     8 |    148,476 |          |
| performance-audits                              |    22 |    147,741 |          |
| test-graph-and-reprobuild-integration           |    12 |    146,508 |          |
| parser-and-lexical-frontier                     |    21 |    146,473 |          |
| batteries-data-web-observability                |    23 |    137,665 |          |
| batteries-governance-and-acceptance             |    18 |    136,826 |          |
| conformance-coverage-and-whole-surface-census   |    15 |    129,110 |          |
| batteries-ecosystem-closure-handoff             |     1 |    124,709 |          |
| production-tooling                              |    13 |    123,233 |          |
| m0-compiler-pipeline-contracts                  |    20 |    118,889 |          |
| batteries-numeric-statistical                   |    17 |    116,995 |          |
| batteries-ui-visualization-notebooks            |    16 |    112,030 |          |
| vertical-slice-acceptance-and-benchmarks        |    11 |    102,462 |          |
| self-hosting-stdlib-and-bootstrap-closure       |    15 |     90,113 |          |
| codetracer-vivafolio-hcr-integrations           |     9 |     79,183 |          |
| turingdb-memwalk-and-serialization              |    15 |     53,463 |          |
| batteries-symbolic-algebra                      |     8 |     47,168 |          |

## Details

### backends-js-wasm-gpu (217,034 tokens, 17 files)

- Persona: Backend engineer: JavaScript, WebAssembly and GPU/WGSL backends and host providers
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: backends-native-asm-cxx-and-registry
- Notes: OVERSIZE (217K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### backends-native-asm-cxx-and-registry (327,869 tokens, 33 files)

- Persona: Backend engineer: backend registry, inline assembly, C/C++/ObjC interop, assembler stress test, native publication (M42\*/M70/M71/M108)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: bootstrap-m0-runtime-and-c-backend, release-profiles-security-and-alpha-gate
- Notes: OVERSIZE (327K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### backends-zk-hdl-and-research (181,248 tokens, 16 files)

- Persona: Hardware/ZK expert: ZK circuit, Groth16, clocked hardware/HDL, ELF provider, research backends
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: backends-native-asm-cxx-and-registry
- Notes: OVERSIZE (181K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### batteries-data-web-observability (137,665 tokens, 23 files)

- Persona: Data/web/observability expert: M90 tables/DB, M91 HTTP/TLS/OAuth/PKI, M92 testing/logging/OTel/CLI config
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: hosted-reactor-network-and-concurrency
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-ecosystem-closure (196,755 tokens, 28 files)

- Persona: Ecosystem reviewer: M96 closure contracts (actors, workflows, MPI, hosted preview, platform services, M96P/M96Z)
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-ecosystem-closure-handoff, batteries-governance-and-acceptance
- Notes: OVERSIZE (196K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-ecosystem-closure-handoff (124,709 tokens, 1 files)

- Persona: Single file: M96-Public-API-And-Workstream-Handoff (124K); review as an index against batteries-ecosystem-closure
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-ecosystem-closure
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-governance-and-acceptance (136,826 tokens, 18 files)

- Persona: Library-programme reviewer: comprehensive batteries profile, M87 migration/authority contracts, M97 acceptance, comparison appendices
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-ecosystem-closure
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-numeric-statistical (116,995 tokens, 17 files)

- Persona: Numerics expert: M89 carriers, floats, decimal/interval, units, statistics, special functions
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-symbolic-algebra, batteries-scientific-and-ml
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-scientific-and-ml (218,443 tokens, 27 files)

- Persona: Scientific-computing/ML expert: M94 arrays, linear algebra/autodiff, ONNX/DLPack, geometry, M41 stress test, M96R-V
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-numeric-statistical, backends-js-wasm-gpu
- Notes: OVERSIZE (218K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-symbolic-algebra (47,168 tokens, 8 files)

- Persona: CAS expert: M93 exact algebra, rewriting, e-graphs, solver domains, M96Q
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-numeric-statistical, proof-library-and-tactics
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-text-archive-handoffs-and-corrections (160,706 tokens, 13 files)

- Persona: Library reviewer: M88 handoff, correction and amendment documents (Public-API handoff, closed profiles/test cases)
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-text-document-archive
- Notes: OVERSIZE (160K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### batteries-text-document-archive (148,476 tokens, 8 files)

- Persona: Text/archive library expert: M88 package contract, operational semantics, regex/parser/compression/ZIP
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-text-archive-handoffs-and-corrections
- Notes: Primer ~27K tokens (not in est_tokens).

### batteries-ui-visualization-notebooks (112,030 tokens, 16 files)

- Persona: UI/visualization expert: M95 + M96W-Y + M109 typed pug UI, rendering, notebooks
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: batteries-scientific-and-ml
- Notes: Primer ~27K tokens (not in est_tokens).

### bootstrap-m0-runtime-and-c-backend (162,709 tokens, 23 files)

- Persona: Bootstrap/CTFE and C-family backend engineer: bootstrap contracts, POSIX runtime, ELF/object identity, M0 C backend
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: parser-and-lexical-frontier, backends-native-asm-cxx-and-registry
- Notes: OVERSIZE (162K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### certified-core-proofs-and-verification (201,679 tokens, 37 files)

- Persona: Proof-assistant/type-theory expert: trusted core, certificates, inductives, certified compiler architecture, verified pipeline M100-M105
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md, Trusted-Core.md
- Seams: proof-library-and-tactics, m0-compiler-pipeline-contracts
- Notes: OVERSIZE (201K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~44K tokens (not in est_tokens).

### codetracer-vivafolio-hcr-integrations (79,183 tokens, 9 files)

- Persona: Tooling integrator: CodeTracer trace metadata, Vivafolio bootstrap, HCR reporting and versioned state migration (M28-M30, M114)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: test-graph-and-reprobuild-integration
- Notes: Primer ~26K tokens (not in est_tokens).

### compiler-ir-queries-and-server (283,326 tokens, 35 files)

- Persona: Compiler architect: IR layers, demand-driven query graph, semantic linking, stable identity, compiler server, LSP (M36/M56/M57)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: m0-compiler-pipeline-contracts, language-semantics-memory-and-concurrency, production-tooling
- Notes: OVERSIZE (283K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### conformance-claims-and-registries (312,482 tokens, 28 files)

- Persona: Conformance auditor: M49 claim/example/trust-policy registries and shard alignment reviews (mostly generated registries)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: conformance-coverage-and-whole-surface-census
- Notes: Mostly generated org registries (M49-Claim-Registry-A..F); poor reviewer value per token; consider sampling. OVERSIZE (312K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### conformance-coverage-and-whole-surface-census (129,110 tokens, 15 files)

- Persona: Conformance auditor: M49T coverage enforcement, M49W whole-surface census, feature-census docs
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: conformance-claims-and-registries
- Notes: Primer ~26K tokens (not in est_tokens).

### hosted-platform-and-stdlib-core (188,890 tokens, 31 files)

- Persona: Stdlib/OS-platform expert: stdlib core carriers, hosted platform base (paths, process, streams, heap), serialization, native libs/plugins, Windows (M69/M79/M82/M84-M86)
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: hosted-reactor-network-and-concurrency, turingdb-memwalk-and-serialization
- Notes: OVERSIZE (188K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### hosted-reactor-network-and-concurrency (213,332 tokens, 16 files)

- Persona: Systems runtime expert: native concurrency, POSIX sync, reactor, DNS/TLS/HTTP client, bytestreams (M80/M81)
- Primer: Language-Overview.md, Glossary.md, Comprehensive-Standard-Library-And-Batteries-Profile.md
- Seams: hosted-platform-and-stdlib-core, language-semantics-memory-and-concurrency
- Notes: OVERSIZE (213K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~27K tokens (not in est_tokens).

### implementation-governance-and-roadmap (290,762 tokens, 34 files)

- Persona: Programme reviewer: roadmap, milestone governance, ratchets, evidence playbooks, test-catalog/plan docs, repository layout; mostly process, low design depth
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: performance-audits, conformance-claims-and-registries
- Notes: Process/status docs, not design specs. Status-And-Roadmap.md says "initial specification seed" and may be stale vs 98+ milestones. OVERSIZE (290K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### language-semantics-memory-and-concurrency (192,655 tokens, 38 files)

- Persona: PL semantics expert: ownership, pointers, constructors, errors/effects, async/atomics, protocols and typestate, abstract machine contracts M35/M38/M59-M65
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: certified-core-proofs-and-verification, hosted-reactor-network-and-concurrency
- Notes: OVERSIZE (192K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### language-surface-and-grammar (293,271 tokens, 58 files)

- Persona: Language designer: surface syntax, grammar, macros/staging, CLI & homepage examples; normative surface profiles
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: parser-and-lexical-frontier, language-semantics-memory-and-concurrency, compiler-ir-queries-and-server
- Notes: Includes CLI/\*.md and examples/home-page. Contains many "Planned normative" statuses: not implemented. OVERSIZE (293K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### m0-compiler-pipeline-contracts (118,889 tokens, 20 files)

- Persona: Compiler implementer: M0 body-pipeline, FlowIR, surface-to-core, compiler-server and LSP implementation contracts
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: compiler-ir-queries-and-server, certified-core-proofs-and-verification
- Notes: Primer ~26K tokens (not in est_tokens).

### package-graph-and-reprobuild-distribution (184,210 tokens, 29 files)

- Persona: Package/supply-chain expert: package graph, conflict policy, interchange contracts, SPDX distribution, live Reprobuild workflow (M43/M43B/M50/M83)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: test-graph-and-reprobuild-integration, production-tooling
- Notes: OVERSIZE (184K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### parser-and-lexical-frontier (146,473 tokens, 21 files)

- Persona: Parser/lexer engineer: lexical, Unicode, literal, full-surface parser frontier and expanded-surface milestones (M34/M58/M58W)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: language-surface-and-grammar, bootstrap-m0-runtime-and-c-backend
- Notes: Primer ~26K tokens (not in est_tokens).

### performance-audits (147,741 tokens, 22 files)

- Persona: Performance reviewer: M33P/M43P/M55P/M72P audit contracts, sealed capture and work-packet protocols
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: vertical-slice-acceptance-and-benchmarks, release-profiles-security-and-alpha-gate
- Notes: Process-heavy audit contracts. Primer ~26K tokens (not in est_tokens).

### production-tooling (123,233 tokens, 13 files)

- Persona: Developer-tooling expert: extension host, check/SARIF, docs rendering, review projection, tooling integration (M51/M72)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: compiler-ir-queries-and-server, package-graph-and-reprobuild-distribution
- Notes: Primer ~26K tokens (not in est_tokens).

### proof-library-and-tactics (170,256 tokens, 30 files)

- Persona: Formal-methods expert: tactics, proof library substrate, SMT/VCG, refinements and cost models (M31/M39/M40/M67/M68)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: certified-core-proofs-and-verification
- Notes: OVERSIZE (170K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### release-profiles-security-and-alpha-gate (252,444 tokens, 23 files)

- Persona: Release/security engineer: backend release profiles, security/sandbox profiles, public-alpha gate, four-system portability (M52-M55)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: backends-native-asm-cxx-and-registry, performance-audits
- Notes: OVERSIZE (252K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### self-hosting-stdlib-and-bootstrap-closure (90,113 tokens, 15 files)

- Persona: Self-hosting engineer: stdlib foundation, seed-built compiler, bootstrap fixpoint (M48/M73/M74)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: translation-corpus-and-differential-probes, hosted-platform-and-stdlib-core
- Notes: Primer ~26K tokens (not in est_tokens).

### test-graph-and-reprobuild-integration (146,508 tokens, 12 files)

- Persona: Build-system integrator: test graph, observation wire profile, Reprobuild consumer contracts (M26/M27)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: package-graph-and-reprobuild-distribution, codetracer-vivafolio-hcr-integrations
- Notes: Primer ~26K tokens (not in est_tokens).

### translation-corpus-and-differential-probes (161,854 tokens, 20 files)

- Persona: Migration engineer: adaptation control plane, bootstrap translation, workspace analysis, differential probes (M44-M47)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: self-hosting-stdlib-and-bootstrap-closure
- Notes: OVERSIZE (161K > 150K): split along milestone number / spec-vs-profile-vs-algorithms axis before submission, or submit the normative contract files first. Primer ~26K tokens (not in est_tokens).

### turingdb-memwalk-and-serialization (53,463 tokens, 15 files)

- Persona: Storage/serialization expert: TuringDB core, MemWalk encoding/hashing, RMDF wire, persistent store
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: compiler-ir-queries-and-server
- Notes: Primer ~26K tokens (not in est_tokens).

### vertical-slice-acceptance-and-benchmarks (102,462 tokens, 11 files)

- Persona: Release/perf engineer: vertical-slice benchmark harness and toy-subset/safe-systems acceptance (M32/M33/M33S)
- Primer: Language-Overview.md, Glossary.md, Compiler-Architecture.md
- Seams: performance-audits, test-graph-and-reprobuild-integration
- Notes: Primer ~26K tokens (not in est_tokens).

### \_unclustered

- **milestones**: 152 files, 6,487,118 tokens. 152 \*.milestones.org (6.5M tokens). Status/plan docs, not review targets; M054 188K, M055 508K, M055P 425K, M043P 241K, M096 276K alone exceed budget. Each M-file belongs to the spec cluster of the same M-number; review per-milestone only on demand.
- **test_catalog**: 51 files, 1,490,666 tokens. Prior-art upstream test corpus catalogs (nim.org 750K tokens, lean.org 269K, fstar.org 174K). Data, not specs.
- **upstream_review_ledger**: 6 files, 91,869 tokens. Excluded from the existing repomix by the repo Justfile; process data.
- **resources**: 1 files, 54,024 tokens. Raw conversation transcript about Lean/F\*; non-spec.
- **marketing**: 12 files, 24,016 tokens. Marketing/positioning; not design specs (24K).
- **tests**: 30 files, 4,516 tokens. Golden fixtures for checker tests.
- **agent_files**: 4 files, 2,200 tokens. AGENTS/CLAUDE/.agents/.github instruction files.
  - milestones M000-M033: 49 files, 1,534,547
  - milestones M034-M054: 32 files, 2,790,517
  - milestones M055-M066: 14 files, 1,407,381
  - milestones M067-M098: 41 files, 597,116
  - milestones M099+: 16 files, 157,556

## Stale / status-doc flags

- Status-And-Roadmap.md: says "initial specification seed. No current GRIP compiler is defined" - likely stale vs milestones through M115.
- Roughly 60+ docs carry "Planned normative" status (e.g. M94/M96 packages): not implemented, design intent only.
- M33S-Direct-Memory-Analysis-Integration-Contract.md has a Status mentioning superseded/historical content - check.
- Many _-Reviewed-_-Source-Manifest, _-Artifact-And-Authority-Profile-V0 and_-Fixture-Contract files are mechanical per-milestone sets; reviewers will see repetitive structure.
- GRIP-Implementation.milestones.org and Agent-Sized-Implementation-Milestones.md are status/plan docs, not specs.

## metacraft-specs + vivafolio + turing-db-specs

# Clusters: metacraft-specs, vivafolio-specs, turing-db-specs (fragment)

Source-of-truth note: these repos were read from `~/m/dev/<repo>` (real git clones, current). `~/metacraft/` copies of reprobuild-specs/nixos-modules are stale, non-git dirs; `~/metacraft/vivafolio-docs` exists only there and is a pre-rename stale copy of `vivafolio-specs` (see unclustered). Token estimate = bytes/4, md and org files only (non-md assets such as `infrastructure/back-office/db/*.sql`, harness scripts and `infrastructure/cloud-database/*` are NOT counted; the back-office baseline bundle carried them). Excluded from inventory: `test-logs/` (generated). Worktrees skipped: none in this scope.

Past campaigns (evidence: Justfile `repomix-*` targets in metacraft-specs): `repomix-back-office-database` (baseline, ~450K tokens in its last bundle), `repomix-partner-program`, `repomix-cross-product-tenancy`, `repomix-shared-database`, `repomix-cloud-architecture`. Output files present in `~/Documents/repomix`: `Metacraft-Back-Office-Database-Review.md` (its start is a Justfile excerpt, not a repomix header, so no `## File:` list exists; reconstructed from the Justfile patterns), `Metacraft-Partner-Program.md`, `Terraform-Shared-Infrastructure.md`, `Infra-Terraform-Docs.md`. No bundle files for the tenancy/shared-database targets.

## Summary

| Cluster                                     | Repo            |  Tokens | Files | Primer tokens | Flag                                    |
| ------------------------------------------- | --------------- | ------: | ----: | ------------: | --------------------------------------- |
| back-office-database                        | metacraft-specs | 873,974 |    27 |               | BASELINE, >150K (aggregate; use bod-\*) |
| bod-core-design                             | metacraft-specs | 144,965 |     5 |               |                                         |
| bod-schema                                  | metacraft-specs | 143,262 |     2 |     see below |                                         |
| bod-partner-finance                         | metacraft-specs | 138,007 |     9 |               |                                         |
| bod-privacy-reliability-integration         | metacraft-specs | 146,047 |     3 |     see below |                                         |
| bod-implementation-plan                     | metacraft-specs | 221,325 |     1 |     see below | >150K                                   |
| partner-program                             | metacraft-specs | 121,781 |    16 |               | past campaign                           |
| cross-product-tenancy-and-shared-database   | metacraft-specs |  50,146 |     2 |     see below | past campaign (targets only)            |
| customer-identity-sso                       | metacraft-specs |  82,806 |     3 |     see below |                                         |
| metacraft-api-gateway                       | metacraft-specs |  75,089 |     6 |     see below |                                         |
| metacraft-api-milestones                    | metacraft-specs |  99,901 |     1 |     see below |                                         |
| metacraft-api-spikes                        | metacraft-specs |  71,657 |    13 |     see below |                                         |
| interactive-session-substrate               | metacraft-specs |  30,033 |     7 |               |                                         |
| shared-git-service                          | metacraft-specs |  39,361 |     5 |     see below |                                         |
| shared-vpn-service                          | metacraft-specs |  42,235 |     5 |     see below |                                         |
| shared-services-platform                    | metacraft-specs |  97,823 |    10 |               |                                         |
| ci-runner-fleet-and-releases                | metacraft-specs | 146,830 |     7 |               |                                         |
| fleet-observability-and-cache-ops           | metacraft-specs |  60,191 |     5 |               |                                         |
| infra-governance-and-terraform              | metacraft-specs |  35,548 |     6 |               |                                         |
| repro-only-environments-and-test-amendments | metacraft-specs |  47,455 |    27 |               |                                         |
| company-and-positioning                     | metacraft-specs |  20,977 |     6 |               | <30K                                    |
| issues-fleet                                | metacraft-specs | 109,144 |    88 |               | non-spec/stale                          |
| issues-tooling-infra                        | metacraft-specs |  80,161 |    66 |               | non-spec/stale                          |
| issues-tooling-actions                      | metacraft-specs |  77,003 |    55 |               | non-spec/stale                          |
| issues-back-office                          | metacraft-specs |  40,979 |    65 |               | non-spec/stale                          |
| vivafolio-protocol-and-contracts            | vivafolio-specs | 127,555 |    31 |     see below |                                         |
| vivafolio-hosted-saas                       | vivafolio-specs |  41,844 |     7 |     see below |                                         |
| vivafolio-legacy-docs                       | vivafolio-specs |  81,444 |    21 |               | non-spec/stale                          |
| vivafolio-marketing                         | vivafolio-specs |  24,413 |    13 |               | <30K non-spec/stale                     |
| turing-db-core                              | turing-db-specs |   8,844 |     5 |               | <30K                                    |

## Details

### back-office-database (metacraft-specs, ~873,974 tokens, 27 files)

- Rationale: BASELINE. Greenfield PostgreSQL back-office DB design (ledger, partner finance, privacy/erasure, reliability, integration). Persona: staff database/financial-systems architect + privacy engineer.
- Primer: none
- Seams: partner-program, cross-product-tenancy-and-shared-database, customer-identity-sso, metacraft-api-gateway
- Notes: PAST CAMPAIGN BASELINE: Justfile target repomix-back-office-database (output Metacraft-Back-Office-Database-Review.md, ~450K tokens, run repeatedly). Mirrors the md/org members of REPOMIX*BACK_OFFICE_DB_ONLY + partner core that exist in this repo today; the original bundle ALSO carried non-md files (db/schema.sql, db/tests, db/harness, db/vault, readiness-*.txt, generated gate report) and files from sibling repos (metacraft-dev-guidelines policies database-design-guidelines/systems-of-record/license-signing-operations/continuous-benchmarking/documentation-conventions, codetracer-specs licensing specs + Database-Design-Audit-2026-08 + one issue, metacraft-web BackOffice-Production.milestones.org), listed as primers. NOTE ~/Documents/repomix/Metacraft-Back-Office-Database-Review.md currently begins with a Justfile excerpt, not the usual repomix header (no "## File:" lines) so the file list was reconstructed from the Justfile patterns. EXCEEDS 150K: use the bod-\_ sub-clusters for fresh rounds; generated schema-reference is derivable and could be dropped.

### bod-core-design (metacraft-specs, ~144,965 tokens, 5 files)

- Rationale: Back-office DB main spec: reviewer guide, decisions D1-D26, staff console. Persona: database architect.
- Primer: none
- Seams: bod-schema, bod-partner-finance, bod-privacy-reliability-integration, bod-implementation-plan
- Notes: Sub-cluster of back-office-database.

### bod-schema (metacraft-specs, ~143,262 tokens, 2 files)

- Rationale: Table-level schema and generated reference. Persona: PostgreSQL schema/constraint reviewer.
- Primer: infrastructure/back-office/metacraft-back-office-database.md
- Seams: bod-core-design, cross-product-tenancy-and-shared-database
- Notes: Sub-cluster. schema-reference.generated.md is generated (69K) and could be dropped to ~76K tokens. Primer is the 124K-token core spec (counted separately), so a real submission is ~267K: flag; drop the generated reference (~69K) or submit schema.md with only the decisions section of the spec.

### bod-partner-finance (metacraft-specs, ~138,007 tokens, 9 files)

- Rationale: Partner commissions, settlement, ledger accounting rules in the DB. Persona: fintech/accounting-systems reviewer.
- Primer: none
- Seams: partner-program, bod-schema
- Notes: Sub-cluster; overlaps partner-program cluster.

### bod-privacy-reliability-integration (metacraft-specs, ~146,047 tokens, 3 files)

- Rationale: GDPR erasure/crypto-shredding, DR/HA, outbox/inbox edges. Persona: privacy engineer + SRE.
- Primer: infrastructure/back-office/metacraft-back-office-database.md
- Seams: customer-identity-sso, metacraft-api-gateway, bod-schema
- Notes: Sub-cluster.

### bod-implementation-plan (metacraft-specs, ~221,325 tokens, 1 files)

- Rationale: Milestone plan with generated evidence counts. Persona: delivery/QA lead.
- Primer: infrastructure/back-office/metacraft-back-office-database.md
- Seams: bod-core-design, issues-back-office
- Notes: Single 221K-token file: exceeds 150K and cannot be split by file; needs section-wise submission or only milestones whose status changed. Also a status doc.

### partner-program (metacraft-specs, ~121,781 tokens, 16 files)

- Rationale: BASELINE-ish. Reseller/partner program: mechanics, economics, ledger, resellers, portal, runbooks, production plan. Persona: B2B partner-program/finance product reviewer.
- Primer: none
- Seams: bod-partner-finance, back-office-database, customer-identity-sso
- Notes: PAST CAMPAIGN: Justfile target repomix-partner-program; ~/Documents/repomix/Metacraft-Partner-Program.md exists. Reseller-Program.status.org is a status doc (20K).

### cross-product-tenancy-and-shared-database (metacraft-specs, ~50,146 tokens, 2 files)

- Rationale: Cross-product tenant model and shared cloud DB evolution. Persona: multi-tenant SaaS architect.
- Primer: company/mission-and-positioning.md, company/metacraft-labs-web-site.md, infrastructure/customer-identity-sso.md, infrastructure/metacraft-api-gateway.md, infrastructure/billing-service.md
- Seams: back-office-database, customer-identity-sso, metacraft-api-gateway
- Notes: PAST CAMPAIGN definitions: Justfile targets repomix-cross-product-tenancy, repomix-shared-database, repomix-cloud-architecture (no output file found in ~/Documents/repomix). Original bundles also included infrastructure/cloud-database/{schema.sql,tests,harness} (non-md, present in repo) and context from codetracer-specs, vivafolio-specs, isonim-specs, dev-guidelines policies.

### customer-identity-sso (metacraft-specs, ~82,806 tokens, 3 files)

- Rationale: Zitadel-based shared customer SSO + threat model. Persona: identity/security architect.
- Primer: company/mission-and-positioning.md
- Seams: metacraft-api-gateway, cross-product-tenancy-and-shared-database, bod-privacy-reliability-integration
- Notes:

### metacraft-api-gateway (metacraft-specs, ~75,089 tokens, 6 files)

- Rationale: Edge gateway, tokens, CLI, licence server. Persona: API platform/security architect.
- Primer: infrastructure/customer-identity-sso.md
- Seams: customer-identity-sso, interactive-session-substrate, back-office-database, metacraft-api-milestones, metacraft-api-spikes
- Notes:

### metacraft-api-milestones (metacraft-specs, ~99,901 tokens, 1 files)

- Rationale: Plan for the API/gateway. Persona: delivery lead.
- Primer: infrastructure/metacraft-api-gateway.md
- Seams: metacraft-api-gateway, metacraft-api-spikes
- Notes: Single 100K file; also a status doc.

### metacraft-api-spikes (metacraft-specs, ~71,657 tokens, 13 files)

- Rationale: Per-milestone spike evidence READMEs (api-m2..m15). Persona: API reviewer checking evidence.
- Primer: infrastructure/metacraft-api-gateway.md
- Seams: metacraft-api-gateway, metacraft-api-milestones
- Notes: Evidence/status docs, not specs; low review value alone.

### interactive-session-substrate (metacraft-specs, ~30,033 tokens, 7 files)

- Rationale: Browser/editor session substrate, suspension, reattach. Persona: realtime/web-platform architect.
- Primer: none
- Seams: metacraft-api-gateway, vivafolio-hosted-saas
- Notes: Below 30K-ish; could merge with metacraft-api-gateway.

### shared-git-service (metacraft-specs, ~39,361 tokens, 5 files)

- Rationale: Shared Git service incl. encryption and storage metering. Persona: storage/security architect.
- Primer: infrastructure/Shared-Services-Decisions.md
- Seams: shared-services-platform, shared-vpn-service
- Notes:

### shared-vpn-service (metacraft-specs, ~42,235 tokens, 5 files)

- Rationale: NetBird-based shared VPN control/data plane. Persona: network security architect.
- Primer: infrastructure/Shared-Services-Decisions.md
- Seams: shared-services-platform, shared-git-service
- Notes:

### shared-services-platform (metacraft-specs, ~97,823 tokens, 10 files)

- Rationale: Shared-services decisions, inventory, blast radius, production plan. Persona: platform/SRE architect.
- Primer: none
- Seams: shared-git-service, shared-vpn-service, fleet-observability-and-cache-ops
- Notes:

### ci-runner-fleet-and-releases (metacraft-specs, ~146,830 tokens, 7 files)

- Rationale: CI runner pools, tool release pipelines, distribution. Persona: release/CI engineer.
- Primer: none
- Seams: fleet-observability-and-cache-ops, repro-only-environments-and-test-amendments, issues-fleet
- Notes: tool-release-test-audit-2026-10-02 is a dated audit (status doc).

### fleet-observability-and-cache-ops (metacraft-specs, ~60,191 tokens, 5 files)

- Rationale: Monitoring/alerting and binary-cache operations. Persona: SRE.
- Primer: none
- Seams: ci-runner-fleet-and-releases, infra-governance-and-terraform
- Notes:

### infra-governance-and-terraform (metacraft-specs, ~35,548 tokens, 6 files)

- Rationale: Terraform bootstrap/migration, GitHub governance. Persona: cloud/IaC engineer.
- Primer: none
- Seams: fleet-observability-and-cache-ops, ci-runner-fleet-and-releases
- Notes: Terraform bundles for the infra repo exist in ~/Documents/repomix (Terraform-Shared-Infrastructure.md, Infra-Terraform-Docs.md): partial prior coverage, in another repo.

### repro-only-environments-and-test-amendments (metacraft-specs, ~47,455 tokens, 27 files)

- Rationale: Repro-only environment campaign and per-test spec amendments. Persona: build-systems engineer.
- Primer: none
- Seams: ci-runner-fleet-and-releases
- Notes: Baseline/evidence docs are dated status records; spec/Testing/\* are 23 tiny amendment notes.

### company-and-positioning (metacraft-specs, ~20,977 tokens, 6 files)

- Rationale: Mission, web-site topology, cloud credits. Persona: product/strategy reviewer.
- Primer: none
- Seams: cross-product-tenancy-and-shared-database
- Notes: Small (<30K); non-technical. Treat as primer for others.

### issues-fleet (metacraft-specs, ~109,144 tokens, 88 files)

- Rationale: Open defects on CI runner fleet, macOS/Windows/Linux pools, GOSTI/libvirt, CVM.
- Primer: none
- Seams: ci-runner-fleet-and-releases
- Notes: Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-tooling-infra (metacraft-specs, ~80,161 tokens, 66 files)

- Rationale: Open defects in terraform CI, cloud credentials, home/observability, misc infra.
- Primer: none
- Seams: infra-governance-and-terraform, fleet-observability-and-cache-ops
- Notes: Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-tooling-actions (metacraft-specs, ~77,003 tokens, 55 files)

- Rationale: Open defects in shared actions, setup-\* actions, reprobuild rollout, hooks, release lanes.
- Primer: none
- Seams: ci-runner-fleet-and-releases, repro-only-environments-and-test-amendments
- Notes: Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### issues-back-office (metacraft-specs, ~40,979 tokens, 65 files)

- Rationale: Open defects against the back-office DB spec: use as findings baseline / do-not-rediscover list for the back-office clusters.
- Primer: none
- Seams: bod-core-design, bod-schema, bod-privacy-reliability-integration
- Notes: Defect RECORDS (one file per open issue; resolved = deleted), not specs. Supplementary context only; submit with the owning spec cluster. Stale as soon as issues are fixed.

### Unclustered

AGENTS.md: agent boilerplate; .agents/AGENTS.md: agent boilerplate duplicate; .github/copilot-instructions.md: agent boilerplate duplicate; issues/README.md: folder README

Files: .agents/AGENTS.md, .github/copilot-instructions.md, AGENTS.md, issues/README.md

### vivafolio-protocol-and-contracts (vivafolio-specs, ~127,555 tokens, 31 files)

- Rationale: Vivafolio architecture: Block Protocol embedding, app-core/LSP/viewer contracts, official blocks, dev server, contract-first migration plans. Persona: editor-extension / protocol architect.
- Primer: docs/current/spec/Vivafolio-Overview.md
- Seams: vivafolio-hosted-saas, turing-db-core
- Notes: Plans/\*.milestones.org are status/plan docs; docs/current/IndexingService-TableView-Integration-Review.md and VSCode-Testing-Tools.md are review/tooling notes rather than normative specs. Also supplies context for cross-product tenancy bundle (Vivafolio-Overview.md, Vivafolio-Hosted-Workspace-SaaS.md are in the tenancy-UX repomix context).

### vivafolio-hosted-saas (vivafolio-specs, ~41,844 tokens, 7 files)

- Rationale: Hosted multi-tenant Git-backed workspace SaaS: backend API, live sync, teams, commercial launch. Persona: SaaS backend architect.
- Primer: docs/current/spec/Vivafolio-Overview.md
- Seams: vivafolio-protocol-and-contracts, cross-product-tenancy-and-shared-database, customer-identity-sso
- Notes: Below 30K tokens; could be merged with the metacraft cross-product-tenancy cluster as context. Has seam to metacraft-specs infrastructure/cross-product-tenancy-and-collaboration-ux.md.

### vivafolio-legacy-docs (vivafolio-specs, ~81,444 tokens, 21 files)

- Rationale: Prototype-era (vivafolio-legacy) POC docs, E2E status logs. Persona: none; archival.
- Primer: none
- Seams: vivafolio-protocol-and-contracts
- Notes: STALE/ARCHIVAL: records the frozen vivafolio-legacy prototype (see Vivafolio-Legacy-Repository-State.md). Includes status logs (Vivafolio-E2E-Test-Status.md, Windows-Dev-Env-Status.md, LSP Integration Status.md). Not recommended for review campaigns.

### vivafolio-marketing (vivafolio-specs, ~24,413 tokens, 13 files)

- Rationale: Website IA, personas, one-pagers, blind tests. Persona: product marketing.
- Primer: none
- Seams: none
- Notes: Non-spec marketing material; low priority.

### Unclustered

vivafolio-specs AGENTS.md boilerplate. ALL vivafolio-docs files (only at ~/metacraft/vivafolio-docs, 59 files) are an older pre-rename copy of vivafolio-specs: identical except docs/current/spec/{Vivafolio-Core-Libraries,Vivafolio-Hosted-Workspace-SaaS,Vivafolio-Overview}.md (older versions), lacks Vivafolio-GRIP-Scientific-Computing.md, Marketing/, docs of .agents; stale duplicate, skipped.

Files: .agents/AGENTS.md, AGENTS.md, (vivafolio-docs, whole repo) 59 files

### turing-db-core (turing-db-specs, ~8,844 tokens, 5 files)

- Rationale: Turing DB incremental-computation engine API and adapter layers. Persona: incremental-computation / database-engine architect.
- Primer: none
- Seams: vivafolio-protocol-and-contracts, grip-specs (other fork), reprobuild (build engine)
- Notes: Tiny (~9K tokens): below 30K; bundle with a consumer spec (e.g. reprobuild TuringDB-Core-Extraction.md, Vivafolio-TuringDB-Integration.md) for a useful review. Plans/Turing-DB-Core.milestones.org is a plan/status doc.

### Unclustered

agent boilerplate

Files: AGENTS.md, .agents/AGENTS.md

## Stale / status-doc flags

- `infrastructure/back-office-database.milestones.org` (221K), `Metacraft-API.milestones.org` (100K), `Shared-Services-Production.milestones.org` (59K), `customer-identity-sso.milestones.org` (56K): large plan docs mixing spec and status; single files over or near the budget.
- `infrastructure/Reseller-Program.status.org`, `tool-release-test-audit-2026-10-02.md`, `repro-only-environments-{baseline,workflow-evidence}-*.md`, `infrastructure/spikes/**`, `infrastructure/back-office/prototype-inventory.md`, `handoff-manifest.md`: dated status/evidence records.
- `schema-reference.generated.md`: generated; derivable.
- `issues/` (274 files, ~307K tokens): open defect records, deleted on resolution; not specs. Clustered by topic as supplementary context only.
- `spec/Testing/*` (23 files): tiny amendment notes.
- `legal/open-questions.md`: legal open questions; included in the back-office clusters because the baseline bundle shipped it.
- `docs/legacy/**` in vivafolio-specs: archival prototype material.
- `test-logs/` in metacraft-specs: generated, excluded.

## ing3-specs (a stale worktree of codetracer-specs)

# ing3-specs clusters

**Relationship**: ~/m/dev/ing3-specs is a linked git worktree (`.git` is a file) of ~/m/dev/codetracer-specs (same origin metacraft-labs/codetracer-specs), on branch `ing3-refusal-semantics`, 1 commit ahead of `latest` as of 2026-09-09. The main clone codetracer-specs is ~8,160 commits ahead (2026-11-25; layout moved on, e.g. no Front-Ends/IsoNim there any more). So ing3-specs is a STALE worktree snapshot: clusters here are valid for the Sept layout only; prefer running the codetracer-specs partition. Only distinctive content: BlockTracer ING-3 `refusalReason` overlay change.

Past review baselines (~/Documents/repomix): Multi-Core-Recorder.md, BlockTracer-Review.md, Noir-Studio-Review.md, CodeTracer-Identity.md, CodeTracer-Noir-Web-Tools.md, Metacraft-Back-Office-Database-Review.md. Justfile also has repomix-codetracer-algorithms.

Total 9134478 tokens, 777 files. Est tokens = bytes/4, files only (primers extra).

| cluster                                              | tokens | files | notes                                                                                                                                          |
| ---------------------------------------------------- | -----: | ----: | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| process-and-status-docs                              |  35422 |    10 | NOT SPEC (agent instructions, CI stabilization notes, grant status). Exclude.                                                                  |
| mcp-embed-sdk-integrations                           |  55385 |    10 |                                                                                                                                                |
| back-office-database-audit                           |  25021 |     4 | PAST REVIEW BASELINE: ~/Documents/repomix/Metacraft-Back-Office-Database-Review.md (bundle contains Front-Ends/IsoNim/metacraft-billing-serv   |
| architecture-and-conventions                         | 125899 |    34 | Glossary/Component-Architecture/Documentation-Conventions are primers rather than review targets.                                              |
| codetracer-ci                                        | 147558 |    13 | 147.5K near cap; ~100K is milestone material.                                                                                                  |
| recording-refactorings-and-type-contracts            | 127704 |    11 | Refactoring-Plans/Recording-Identifier-Migration.status.org 36K is a status log.                                                               |
| identity-and-licensing                               |  87374 |     7 | PAST REVIEW BASELINE: ~/Documents/repomix/CodeTracer-Identity.md (98KB, ~25K tokens; repomix-identity).                                        |
| mcr-core-architecture-plans-status                   |  99451 |    22 | Status docs (\*.status.org / Spec-Gaps-Audit); stale-prone; not design specs.                                                                  |
| native-backend-and-hcr                               | 132741 |    21 |                                                                                                                                                |
| native-backend-and-hcr-plans-status                  | 102112 |     8 | Plan/status material.                                                                                                                          |
| blocktracer-product-frontend                         |  84460 |    12 | PAST REVIEW BASELINE: ~/Documents/repomix/BlockTracer-Review.md (1.9MB, ~480K tokens, 79 files; Justfile repomix-blocktracer(-specs/-plan/-d   |
| blocktracer-plan                                     | 101450 |     3 | Plan docs (BlockTracer.milestones.org 70K); Justfile repomix-blocktracer-plan baseline.                                                        |
| blocktracer-pipeline-security-deploy                 | 123645 |    12 | Baseline as for blocktracer-product-frontend. 124K.                                                                                            |
| language-recorders                                   |  65301 |    13 |                                                                                                                                                |
| language-recorders-plans-status                      | 111171 |     5 | Plan/status.                                                                                                                                   |
| deepreview-spec                                      |  73323 |     9 |                                                                                                                                                |
| deepreview-plan-gui-agentic                          |  96930 |     4 | Milestone/status docs; DeepReview.status.org is a status doc.                                                                                  |
| deepreview-plan-review-and-diff                      | 100532 |     3 | Milestone docs.                                                                                                                                |
| isonim-core-and-tui                                  | 141609 |    28 | 146K near cap; many \*.status.md logs.                                                                                                         |
| isonim-editor                                        |  60202 |     2 |                                                                                                                                                |
| isonim-editor-plans-status                           | 108983 |    13 | Plan/status material.                                                                                                                          |
| isonim-platform                                      | 136389 |    13 |                                                                                                                                                |
| value-origin-spec                                    |  95708 |     7 |                                                                                                                                                |
| mcr-visual-replay-spec                               |  62604 |     7 |                                                                                                                                                |
| marketing-and-website-nonspec                        |  91910 |    22 | NOT SPEC: marketing copy/screencast plans; exclude from design review.                                                                         |
| nim-compiler-tooling                                 |  70843 |     7 |                                                                                                                                                |
| observability-platform-spec                          |  47664 |     8 |                                                                                                                                                |
| observability-platform-plan                          | 116207 |     2 | Plan docs.                                                                                                                                     |
| gui-planned-features                                 |  79425 |     9 |                                                                                                                                                |
| gui-planned-features-plans-status                    | 147310 |    11 | 147K; status docs (GUI-Test-Stabilization-2026-05.status.org, Column-Aware-Navigation.status.org etc.), likely stale.                          |
| aztec-avm-and-noir-recorder-specs                    | 104606 |    14 | upstream-bugs/\*/ISSUE.md are bug reports, not specs; Aztec-Grant-Status is a status doc.                                                      |
| launcher-and-packaging                               | 109995 |    28 | runbooks/packaging/\* are operational runbooks, not specs.                                                                                     |
| launcher-and-packaging-plans-status                  | 114372 |     4 | Launcher.status.org and Launcher-Recorder-Compatibility-Tests.milestones.org are plan/status.                                                  |
| test-runner-framework                                | 149517 |     6 | 149.5K at cap; ~110K is milestones.                                                                                                            |
| noir-studio                                          | 117559 |     4 | PAST REVIEW BASELINE: ~/Documents/repomix/Noir-Studio-Review.md (1.29MB, 45 files). Family bundle: CodeTracer-Noir-Web-Tools.md (2.2MB).       |
| smart-contract-recorders-a                           | 148746 |    10 | 148K near cap; mostly \*.status.org progress logs. Overview+Recorder-Architecture-Guide is also a primer for the BlockTracer bundle.           |
| smart-contract-recorders-b                           | 116500 |    10 | Mostly status logs.                                                                                                                            |
| value-origin-milestones-oversize                     | 382132 |     1 | OVERSIZE: single 382K-token milestones file.                                                                                                   |
| aztec-avm-milestones-oversize                        | 437294 |     1 | OVERSIZE: single 437K-token milestones file; plan log, not reviewable as spec.                                                                 |
| browser-replay-and-web                               |  37438 |     3 |                                                                                                                                                |
| ctfs-evolution-plans                                 | 100148 |     8 | Milestone material.                                                                                                                            |
| mcr-emulator-contracts-and-perf                      | 114540 |     9 |                                                                                                                                                |
| mcr-emulator-contracts-and-perf-plans-status         |  51007 |     3 |                                                                                                                                                |
| mcr-async-signal-delivery                            | 151008 |     2 | 151K, at the cap: Async-Signal-Delivery.md alone is 102K. Submit as is or split study from spec. [FLAG >150K]                                  |
| mcr-hooking-and-interposition                        | 124416 |     9 |                                                                                                                                                |
| mcr-hooking-and-interposition-plans-status           | 144908 |     5 | 145K near cap. Early-Bootstrap-Hook-Coverage.status.md alone 58K is a running log, not a spec.                                                 |
| mcr-stage0-landing-logs                              | 762427 |   134 | NOT SPEC: ~762K tokens, 134 files of landing notes / diagnoses. Exclude from review campaigns; only cite individually. Possibly stale/supers   |
| mcr-emulator-architecture-oversize                   | 216607 |     1 | OVERSIZE (216K, single file). Needs splitting by section by hand (spec change) before it can be reviewed; or submit alone with no primers to   |
| mcr-visual-replay-milestones                         | 129949 |     3 | Plan docs, not spec; review only vs the spec cluster.                                                                                          |
| artifact-store-sharing                               |  51483 |     2 |                                                                                                                                                |
| testing-strategy                                     | 104159 |    19 |                                                                                                                                                |
| testing-audits-and-known-failures                    |  71326 |     8 | Dated audits (2026-07/08) and Known-Test-Failures: point-in-time status docs, probably stale.                                                  |
| mcr-address-and-bootstrap-determinism                | 153432 |    10 | [FLAG >150K]                                                                                                                                   |
| mcr-stage0-design-and-audits                         |  44043 |     3 | Companion to mcr-stage0-landing-logs; the design docs only.                                                                                    |
| mcr-windows-port                                     | 153526 |     8 | 153K: marginally over. Includes the 73K CLR recon doc (research log). [FLAG >150K]                                                             |
| mcr-macos-port                                       |  44625 |     3 |                                                                                                                                                |
| mcr-core-architecture                                | 151109 |     7 | PAST REVIEW BASELINE: ~/Documents/repomix/Multi-Core-Recorder.md (Justfile repomix-mcr = MCR/\*\* + overview + RR + CTFS format + Streaming-Zs |
| mcr-cli-and-interfaces                               | 102716 |    32 |                                                                                                                                                |
| gui-viewmodel-and-testing                            |  58698 |     8 |                                                                                                                                                |
| gui-panes-layout-keyboard-etc                        | 124623 |    24 |                                                                                                                                                |
| ctfs-reader-streams-and-refactors                    |  85043 |     9 | Matches Justfile target repomix-codetracer-algorithms (partially; some files listed there e.g. Trace-Files/MCR-Event-Log-Stream exist).        |
| ctfs-trace-format                                    | 101489 |    12 | Part of the MCR baseline bundle (CTFS-Binary-Format) and the Algorithms repomix target.                                                        |
| isonim-editor-status                                 |  89512 |     1 | Status log, not spec.                                                                                                                          |
| isonim-render-stream-status                          | 103085 |     1 | Status log, not spec.                                                                                                                          |
| isonim-tui-milestones                                |  74820 |     1 | Milestones.                                                                                                                                    |
| mcr-windows-clr-milestones-oversize                  | 163022 |     1 | Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.                                              |
| mcr-windows-cascade-inline-milestones                |  58564 |     4 | Milestone/plan material; low review value vs specs.                                                                                            |
| mcr-windows-ctmcr-port-milestones-oversize           | 268987 |     1 | Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.                                              |
| mcr-planned-work-milestones-misc                     | 151981 |    11 | Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.                                              |
| mcr-stage0-and-platform-milestones-oversize          | 170783 |     7 | Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.                                              |
| mcr-emulator-target-architecture-milestones-oversize | 262150 |     1 | Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.                                              |
| mcr-hardware-trace-oracle-milestones                 |  73193 |     2 | Milestone/plan material; low review value vs specs.                                                                                            |
| mcr-cross-task-and-runtime-replay                    | 104607 |    17 |                                                                                                                                                |

## Per-cluster details

### process-and-status-docs (35422 tok, 10 files)

- Persona: Misc process/status docs and agent instruction files.
- Primer: none
- Seams: -
- Notes: NOT SPEC (agent instructions, CI stabilization notes, grant status). Exclude.

### mcp-embed-sdk-integrations (55385 tok, 10 files)

- Persona: MCP server, embed SDK, shell, video capture, GuiAssert.
- Primer: Glossary.md
- Seams: gui-planned-features
- Notes: -

### back-office-database-audit (25021 tok, 4 files)

- Persona: Back-office database design and audit, billing service status.
- Primer: Glossary.md
- Seams: identity-and-licensing, isonim-platform
- Notes: PAST REVIEW BASELINE: ~/Documents/repomix/Metacraft-Back-Office-Database-Review.md (bundle contains Front-Ends/IsoNim/metacraft-billing-service.status.org). Small (<30K): consider pairing with isonim-platform. [FLAG <30K]

### architecture-and-conventions (125899 tok, 34 files)

- Persona: Cross-cutting architecture, conventions, CLI, glossary, repo requirements. Also a candidate primer set.
- Primer: none
- Seams: all
- Notes: Glossary/Component-Architecture/Documentation-Conventions are primers rather than review targets.

### codetracer-ci (147558 tok, 13 files)

- Persona: CodeTracer CI/cluster architecture: backend abstractions, storage, ledger, replay flow.
- Primer: Glossary.md
- Seams: artifact-store-sharing, launcher-and-packaging
- Notes: 147.5K near cap; ~100K is milestone material.

### recording-refactorings-and-type-contracts (127704 tok, 11 files)

- Persona: Language/recording type split, identifier migration, naming alignment, type contracts.
- Primer: Glossary.md
- Seams: language-recorders, mcr-cli-and-interfaces
- Notes: Refactoring-Plans/Recording-Identifier-Migration.status.org 36K is a status log.

### identity-and-licensing (87374 tok, 7 files)

- Persona: Identity + licensing: one account across products, EULA, enterprise licensing, on-prem server.
- Primer: Glossary.md
- Seams: noir-studio, blocktracer-product-frontend, back-office-database-audit
- Notes: PAST REVIEW BASELINE: ~/Documents/repomix/CodeTracer-Identity.md (98KB, ~25K tokens; repomix-identity).

### mcr-core-architecture-plans-status (99451 tok, 22 files)

- Persona: Status/plan docs for MCR subsystems plus replay-determinism status; progress audit rather than design.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Status docs (\*.status.org / Spec-Gaps-Audit); stale-prone; not design specs.

### native-backend-and-hcr (132741 tok, 21 files)

- Persona: Native recorder and hot-code-reloading architect: native backend architecture, target recognition, mixed-trace, HCR.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture, ctfs-trace-format, language-recorders
- Notes: -

### native-backend-and-hcr-plans-status (102112 tok, 8 files)

- Persona: Native-Target-Recognition milestones, HCR streaming, Pxor bugs, etc.
- Primer: Glossary.md
- Seams: native-backend-and-hcr
- Notes: Plan/status material.

### blocktracer-product-frontend (84460 tok, 12 files)

- Persona: Product/frontend reviewer for BlockTracer (PRD, pages, design system, static site, SEO).
- Primer: Glossary.md, BlockTracer/BlockTracer-Overview.md
- Seams: blocktracer-pipeline-security-deploy, noir-studio, identity-and-licensing
- Notes: PAST REVIEW BASELINE: ~/Documents/repomix/BlockTracer-Review.md (1.9MB, ~480K tokens, 79 files; Justfile repomix-blocktracer(-specs/-plan/-deep) already splits specs, plan, deep). The 2026-09 branch is ing3-refusal-semantics adding refusalReason.

### blocktracer-plan (101450 tok, 3 files)

- Persona: BlockTracer milestones and visual design plan.
- Primer: Glossary.md, BlockTracer/BlockTracer-Overview.md
- Seams: blocktracer-product-frontend
- Notes: Plan docs (BlockTracer.milestones.org 70K); Justfile repomix-blocktracer-plan baseline.

### blocktracer-pipeline-security-deploy (123645 tok, 12 files)

- Persona: Chain ingestion, trace pipeline, threat model, deployment: data/security engineer.
- Primer: Glossary.md, BlockTracer/BlockTracer-Overview.md
- Seams: blocktracer-product-frontend, ctfs-trace-format, aztec-avm-and-noir-recorder-specs
- Notes: Baseline as for blocktracer-product-frontend. 124K.

### language-recorders (65301 tok, 13 files)

- Persona: Non-MCR language recorders (GDScript, JS, shell, WASM, PHP, BEAM...).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: native-backend-and-hcr, smart-contract-recorders-a
- Notes: -

### language-recorders-plans-status (111171 tok, 5 files)

- Persona: Language recorder milestones/status (GDScript milestones 67K, BEAM 32K).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: language-recorders
- Notes: Plan/status.

### deepreview-spec (73323 tok, 9 files)

- Persona: DeepReview code-review product spec: API, file format, extension, data collection.
- Primer: Glossary.md
- Seams: deepreview-plan-review-and-diff, deepreview-plan-gui-agentic, gui-panes-layout-keyboard-etc
- Notes: -

### deepreview-plan-gui-agentic (96930 tok, 4 files)

- Persona: DeepReview GUI, agent activity panel, agentic integration, status.
- Primer: Glossary.md
- Seams: deepreview-spec
- Notes: Milestone/status docs; DeepReview.status.org is a status doc.

### deepreview-plan-review-and-diff (100532 tok, 3 files)

- Persona: Review-command, unified diff and forge sharing plans.
- Primer: Glossary.md
- Seams: deepreview-spec, artifact-store-sharing
- Notes: Milestone docs.

### isonim-core-and-tui (141609 tok, 28 files)

- Persona: IsoNim UI framework core, HMR, TUI, platform targets, front-ends overview.
- Primer: Glossary.md, Front-Ends/Front-Ends-Overview.md
- Seams: isonim-editor, isonim-platform, gui-panes-layout-keyboard-etc
- Notes: 146K near cap; many \*.status.md logs.

### isonim-editor (60202 tok, 2 files)

- Persona: IsoNim editor spec (isonim-editor.md 57K) + editor chrome/preview/transport milestones.
- Primer: Glossary.md
- Seams: isonim-core-and-tui, isonim-platform
- Notes: -

### isonim-editor-plans-status (108983 tok, 13 files)

- Persona: Editor milestones, async demo, design-review database.
- Primer: Glossary.md
- Seams: isonim-editor
- Notes: Plan/status material.

### isonim-platform (136389 tok, 13 files)

- Persona: IsoNim hosting platform: multi-tenancy, data protection, nix infra, paas parity, billing, nginx, website.
- Primer: Glossary.md
- Seams: back-office-database-audit, isonim-core-and-tui, identity-and-licensing
- Notes: -

### value-origin-spec (95708 tok, 7 files)

- Persona: Value-origin tracking spec and closure/audit docs.
- Primer: Glossary.md, GUI/GUI-Overview.md
- Seams: gui-panes-layout-keyboard-etc, mcr-core-architecture
- Notes: -

### mcr-visual-replay-spec (62604 tok, 7 files)

- Persona: Visual replay (GPU/graphics capture) spec across MCR, GUI and CTFS streams.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md, Trace-Files/Trace-Files-Overview.md
- Seams: ctfs-trace-format, gui-panes-layout-keyboard-etc
- Notes: -

### marketing-and-website-nonspec (91910 tok, 22 files)

- Persona: Marketing and website docs.
- Primer: none
- Seams: -
- Notes: NOT SPEC: marketing copy/screencast plans; exclude from design review.

### nim-compiler-tooling (70843 tok, 7 files)

- Persona: Nim compiler patches/versions, Pxor bugs, upstream bug reports.
- Primer: Glossary.md
- Seams: test-runner-framework
- Notes: -

### observability-platform-spec (47664 tok, 8 files)

- Persona: Observability platform and Homeostate design + docs.
- Primer: Glossary.md
- Seams: observability-platform-plan, codetracer-ci
- Notes: -

### observability-platform-plan (116207 tok, 2 files)

- Persona: Observability platform milestones (111K single file) and self-healing plan.
- Primer: Glossary.md
- Seams: observability-platform-spec
- Notes: Plan docs.

### gui-planned-features (79425 tok, 9 files)

- Persona: Planned GUI features: auto-hide panes, build output, edit toolbar, request panel, collaborative sessions.
- Primer: Glossary.md, GUI/GUI-Overview.md
- Seams: gui-panes-layout-keyboard-etc, codetracer-ci
- Notes: -

### gui-planned-features-plans-status (147310 tok, 11 files)

- Persona: Status/milestones of planned GUI features.
- Primer: Glossary.md
- Seams: gui-planned-features
- Notes: 147K; status docs (GUI-Test-Stabilization-2026-05.status.org, Column-Aware-Navigation.status.org etc.), likely stale.

### aztec-avm-and-noir-recorder-specs (104606 tok, 14 files)

- Persona: Aztec AVM runtime spec, live chain replay, grant status, upstream bug notes.
- Primer: Glossary.md
- Seams: noir-studio, blocktracer-pipeline-security-deploy, smart-contract-recorders-b
- Notes: upstream-bugs/\*/ISSUE.md are bug reports, not specs; Aztec-Grant-Status is a status doc.

### launcher-and-packaging (109995 tok, 28 files)

- Persona: CodeTracer launcher spec, packaging runbooks, release stabilization, Windows tooling.
- Primer: Glossary.md
- Seams: native-backend-and-hcr, codetracer-ci
- Notes: runbooks/packaging/\* are operational runbooks, not specs.

### launcher-and-packaging-plans-status (114372 tok, 4 files)

- Persona: Launcher status, recorder compatibility test milestones.
- Primer: Glossary.md
- Seams: launcher-and-packaging
- Notes: Launcher.status.org and Launcher-Recorder-Compatibility-Tests.milestones.org are plan/status.

### test-runner-framework (149517 tok, 6 files)

- Persona: Nim parallel test framework and test-runner plans.
- Primer: Glossary.md
- Seams: testing-strategy, nim-compiler-tooling
- Notes: 149.5K at cap; ~110K is milestones.

### noir-studio (117559 tok, 4 files)

- Persona: Noir Studio web product: spec, plan, Verno integration + survey.
- Primer: Glossary.md
- Seams: blocktracer-product-frontend, identity-and-licensing, aztec-avm-and-noir-recorder-specs
- Notes: PAST REVIEW BASELINE: ~/Documents/repomix/Noir-Studio-Review.md (1.29MB, 45 files). Family bundle: CodeTracer-Noir-Web-Tools.md (2.2MB).

### smart-contract-recorders-a (148746 tok, 10 files)

- Persona: Smart-contract recorder status docs (Aiken, Cadence, Cairo, Circom, EVM, Leo) + overview/architecture guide.
- Primer: Glossary.md
- Seams: smart-contract-recorders-b
- Notes: 148K near cap; mostly \*.status.org progress logs. Overview+Recorder-Architecture-Guide is also a primer for the BlockTracer bundle.

### smart-contract-recorders-b (116500 tok, 10 files)

- Persona: Smart-contract recorder status docs (Miden, Move, PolkaVM, Solana, Sway, Tolk).
- Primer: Glossary.md, Planned-Features/Smart-Contract-Languages/Overview.md
- Seams: smart-contract-recorders-a
- Notes: Mostly status logs.

### value-origin-milestones-oversize (382132 tok, 1 files)

- Persona: Value-Origin-Tracking.milestones.org.
- Primer: Glossary.md
- Seams: value-origin-spec
- Notes: OVERSIZE: single 382K-token milestones file.

### aztec-avm-milestones-oversize (437294 tok, 1 files)

- Persona: Aztec AVM runtime milestones.
- Primer: Glossary.md
- Seams: aztec-avm-and-noir-recorder-specs
- Notes: OVERSIZE: single 437K-token milestones file; plan log, not reviewable as spec.

### browser-replay-and-web (37438 tok, 3 files)

- Persona: Browser replay architecture and status.
- Primer: Glossary.md
- Seams: mcr-visual-replay-spec, blocktracer-pipeline-security-deploy
- Notes: -

### ctfs-evolution-plans (100148 tok, 8 files)

- Persona: CTFS lazy-seekable coverage, format evolution milestones, status.
- Primer: Glossary.md, Trace-Files/Trace-Files-Overview.md
- Seams: ctfs-trace-format
- Notes: Milestone material.

### mcr-emulator-contracts-and-perf (114540 tok, 9 files)

- Persona: Emulator replay contracts, Android STK, emulator perf, spec-conformance audits.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-emulator-architecture-oversize, mcr-windows-port, mcr-macos-port
- Notes: -

### mcr-emulator-contracts-and-perf-plans-status (51007 tok, 3 files)

- Persona: Emulator perf milestones and audits.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-emulator-contracts-and-perf
- Notes: -

### mcr-async-signal-delivery (151008 tok, 2 files)

- Persona: Signal/async delivery semantics expert: the spec plus its design study.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-address-and-bootstrap-determinism, mcr-hooking-and-interposition
- Notes: 151K, at the cap: Async-Signal-Delivery.md alone is 102K. Submit as is or split study from spec. [FLAG >150K]

### mcr-hooking-and-interposition (124416 tok, 9 files)

- Persona: Hooking/interposition engineer: hook patterns and writing guide, bootstrap coverage, diagnostics guides.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-stage0-design-and-audits, mcr-windows-port, mcr-core-architecture
- Notes: -

### mcr-hooking-and-interposition-plans-status (144908 tok, 5 files)

- Persona: Hook coverage status and multi-mechanism hooking milestones.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-hooking-and-interposition
- Notes: 145K near cap. Early-Bootstrap-Hook-Coverage.status.md alone 58K is a running log, not a spec.

### mcr-stage0-landing-logs (762427 tok, 134 files)

- Persona: Historical per-landing logs (MW88/MW91/SBI/NextLayer diagnoses).
- Primer: none
- Seams: mcr-stage0-design-and-audits
- Notes: NOT SPEC: ~762K tokens, 134 files of landing notes / diagnoses. Exclude from review campaigns; only cite individually. Possibly stale/superseded by Stage0 design docs.

### mcr-emulator-architecture-oversize (216607 tok, 1 files)

- Persona: Emulator architect: one monolithic 216K-token architecture doc.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-emulator-contracts-and-perf
- Notes: OVERSIZE (216K, single file). Needs splitting by section by hand (spec change) before it can be reviewed; or submit alone with no primers to a long-context model.

### mcr-visual-replay-milestones (129949 tok, 3 files)

- Persona: Visual replay milestones/validation plan (130K).
- Primer: Glossary.md
- Seams: mcr-visual-replay-spec
- Notes: Plan docs, not spec; review only vs the spec cluster.

### artifact-store-sharing (51483 tok, 2 files)

- Persona: Artifact store and sharing service.
- Primer: Glossary.md
- Seams: deepreview-plan-review-and-diff, codetracer-ci
- Notes: -

### testing-strategy (104159 tok, 19 files)

- Persona: Testing guidelines, catalogs, platform matrix, performance targets.
- Primer: Glossary.md
- Seams: testing-audits-and-known-failures, gui-viewmodel-and-testing
- Notes: -

### testing-audits-and-known-failures (71326 tok, 8 files)

- Persona: Dated audits, known failures, baseline status.
- Primer: Glossary.md
- Seams: testing-strategy
- Notes: Dated audits (2026-07/08) and Known-Test-Failures: point-in-time status docs, probably stale.

### mcr-address-and-bootstrap-determinism (153432 tok, 10 files)

- Persona: Deterministic-replay expert (OS address choice, bootstrap, heap, JIT, scheduler).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-cross-task-and-runtime-replay, mcr-hooking-and-interposition, mcr-emulator-contracts-and-perf
- Notes: [FLAG >150K]

### mcr-stage0-design-and-audits (44043 tok, 3 files)

- Persona: Stage-0 injector design: rationale, expansion plan, single-buffer invariant, platform audits.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-hooking-and-interposition, mcr-windows-port, mcr-macos-port
- Notes: Companion to mcr-stage0-landing-logs; the design docs only.

### mcr-windows-port (153526 tok, 8 files)

- Persona: Windows platform engineer: CLR integration spec, internals, RR-pattern bootstrap, Windows replay contract.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-hooking-and-interposition, mcr-stage0-design-and-audits, mcr-emulator-contracts-and-perf
- Notes: 153K: marginally over. Includes the 73K CLR recon doc (research log). [FLAG >150K]

### mcr-macos-port (44625 tok, 3 files)

- Persona: macOS platform engineer: replay symmetry options, Stage0 inject, replay contract, macOS audit.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-windows-port, mcr-hooking-and-interposition
- Notes: -

### mcr-core-architecture (151109 tok, 7 files)

- Persona: MCR recorder architect: the core design of the Multi-Core Recorder (invariants, data model, algorithms, status docs for subsystems).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-cli-and-interfaces, mcr-address-and-bootstrap-determinism, mcr-hooking-and-interposition, ctfs-trace-format
- Notes: PAST REVIEW BASELINE: ~/Documents/repomix/Multi-Core-Recorder.md (Justfile repomix-mcr = MCR/\*\* + overview + RR + CTFS format + Streaming-Zstd + Glossary; ~136K tokens, 24 files). Borderline 150K. [FLAG >150K]

### mcr-cli-and-interfaces (102716 tok, 32 files)

- Persona: MCR/CLI interface reviewer: ct-mcr CLI pages, RPC, library APIs, stream protocol, portable trace format.
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture, ctfs-trace-format
- Notes: -

### gui-viewmodel-and-testing (58698 tok, 8 files)

- Persona: ViewModel architecture, UI/WDIO test catalogs.
- Primer: Glossary.md, GUI/GUI-Overview.md
- Seams: gui-panes-layout-keyboard-etc, testing-strategy
- Notes: -

### gui-panes-layout-keyboard-etc (124623 tok, 24 files)

- Persona: GUI specs: panes, layout, keyboard, omnibox, debugging controls, ViewModel architecture/testing. (merged gui-spec-core).
- Primer: Glossary.md, GUI/GUI-Overview.md
- Seams: value-origin-spec, mcr-visual-replay-spec, isonim-core-and-tui
- Notes: -

### ctfs-reader-streams-and-refactors (85043 tok, 9 files)

- Persona: Seek-based reader, span/request streams, file-backed replay, zstd, trace filters.
- Primer: Glossary.md, Trace-Files/Trace-Files-Overview.md
- Seams: ctfs-trace-format, blocktracer-pipeline-security-deploy
- Notes: Matches Justfile target repomix-codetracer-algorithms (partially; some files listed there e.g. Trace-Files/MCR-Event-Log-Stream exist).

### ctfs-trace-format (101489 tok, 12 files)

- Persona: CTFS binary trace format designer: format, event types, candidates, migration.
- Primer: Glossary.md, Trace-Files/Trace-Files-Overview.md
- Seams: ctfs-reader-streams-and-refactors, mcr-cli-and-interfaces, blocktracer-pipeline-security-deploy
- Notes: Part of the MCR baseline bundle (CTFS-Binary-Format) and the Algorithms repomix target.

### isonim-editor-status (89512 tok, 1 files)

- Persona: isonim-editor.status.org running log (89K).
- Primer: none
- Seams: isonim-editor
- Notes: Status log, not spec.

### isonim-render-stream-status (103085 tok, 1 files)

- Persona: isonim-render-stream.status.org running log (103K).
- Primer: none
- Seams: isonim-core-and-tui
- Notes: Status log, not spec.

### isonim-tui-milestones (74820 tok, 1 files)

- Persona: isonim-tui.milestones.org (75K).
- Primer: Glossary.md
- Seams: isonim-core-and-tui
- Notes: Milestones.

### mcr-windows-clr-milestones-oversize (163022 tok, 1 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-windows-cascade-inline-milestones (58564 tok, 4 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs.

### mcr-windows-ctmcr-port-milestones-oversize (268987 tok, 1 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-planned-work-milestones-misc (151981 tok, 11 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-stage0-and-platform-milestones-oversize (170783 tok, 7 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-emulator-target-architecture-milestones-oversize (262150 tok, 1 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs. OVERSIZE or near-cap, review by section only.

### mcr-hardware-trace-oracle-milestones (73193 tok, 2 files)

- Persona: MCR implementation plan / milestones (not normative spec).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-core-architecture
- Notes: Milestone/plan material; low review value vs specs.

### mcr-cross-task-and-runtime-replay (104607 tok, 17 files)

- Persona: Runtime/scheduler-specific replay (Go, cross-task atomics, omniscient DB algorithms, cooperative/mobile).
- Primer: Glossary.md, Recording-Backends/Recording-Backends-Overview.md
- Seams: mcr-address-and-bootstrap-determinism, mcr-core-architecture
- Notes: -

## Stale / non-spec flags

- Whole repo: stale worktree vs codetracer-specs.
- _.status.org /_.status.md / \*.milestones.org: progress logs (not normative).
- Testing/_Audit-2026-_, Known-Test-Failures, Workspace-Baseline-Status-2026-07-17: point-in-time.
- mcr-stage0-landing-logs: 134 landing/diagnosis files, 762K tokens; exclude.
- Marketing/, Web-Site/, runbooks/packaging/, upstream-bugs/, AGENTS.md/CLAUDE.md/.agents: not design specs.
- Architecture/Path-Handling-Strategy.status.org, Planned-Work/CI-stabilization-202606.md: status.
- Value-Origin-Tracking.milestones.org (382K), Aztec-AVM-Runtime.milestones.org (437K), MCR-Windows-CtMcr-Port.milestones.org (269K), MCR-Emulator-Target-Architecture.milestones.org (262K), MCR-Emulator-Architecture.md (217K): single files over the cap.
