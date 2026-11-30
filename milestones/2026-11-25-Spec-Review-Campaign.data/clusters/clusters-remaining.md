<!-- cspell:disable -->

# Remaining review clusters (repos not covered by the other clustering agents)

Read-only survey; nothing submitted, no repo modified. Token estimate = bytes/4 of the bundled `.md`/`.org` files (primers excluded, as in the other cluster files). Date of survey: 2026-11-25.

## Summary and key findings

- **Repo inventory**: 214 entries in `~/m/dev/repos/*.toml`. Only the toml stubs exist for many; checkouts in `~/m/dev` are missing for ~50 of them (table column "local checkout"). Most missing ones exist in the sibling workspace `~/m/manager` (a fuller clone) or in worktrees (`~/ah/voice-campaign/reproos`, `~/m/ro-ah/reproos`, `~/m/accounting-audit`, `~/m/reprobuild-website-work`). Cluster file lists use whichever copy is newest; each cluster note says where files come from. Checkouts are not guaranteed current: run `git -C <dir> fetch && git status -sb` before bundling.
- **Name mapping**: the `*-pm` repos are the renamed spec repos. Locally `grip-pm = grip-specs`, `vivafolio-pm = vivafolio-specs`, `reprobuild-pm = reprobuild-specs`, `codetracer-pm = codetracer-specs`, `metacraft-pm = metacraft-specs`, `turing-db-pm = turing-db-specs`, `isonim-pm = isonim-pm` (formerly isonim-specs, 4.6M tok in total, mostly milestones/research/issues logs), `vivafolio-legacy = vivafolio`, `gosti = vm-harness`.
- **Not in the 214-repo inventory but present in `~/m/dev`**: `wslock-io-mon` (a git worktree of io-mon, same origin; docs are a subset of io-mon docs, so it is bundled via io-mon only) and `reprobuild-nix-daemon` (not a git repo; C++/Nim source, no docs, nothing to review). ~120 more dirs in `~/m/dev` are worktrees (bt-_, blocktracer-_, specs-\*, ...).
- **"ah-mon"**: there is no repo, spec, file or identifier called `ah-mon`, `ah_mon` or `AH-Mon` in the repo inventory, `~/m/dev`, `~/m/manager` or `~/ah/dev/agent-harbor` (case-insensitive grep over md/org/toml/nim/rs/nix; only `AH_MONITORING*` env-var names, `ah-monitor` CLI/agent-monitor code and issue titles match). The monitoring specs that exist are: (a) **io-mon** (`~/m/dev/io-mon`: event transport and loss freedom, event-interest filter, evidence scope; cluster `io-mon-and-stackable-hooks`), the syscall-interposition monitor shared by reprobuild, CodeTracer test runner and agent-harbor (`stackable-hooks-macos-tools` README says "agent-harbor" is a consumer); (b) agent-harbor specs `specs/AHR-Event-Fusion.md`, `specs/ah-agent-record.md`, `specs/Command-Execution-Tracing.md`, `specs/LLM-Request-Capture.md`, `specs/Static-Binary-Command-Interception*.md`, `specs/3rd-Party-Agents/Monitoring-Transport-Trust-and-Proxy-Research.md`, `specs/Agent-Session-Supervision.md`, `specs/OpenTelemetry-Observability-Export.md` (all inside `~/ah/dev/agent-harbor/specs`, i.e. the agent-harbor clustering agent's scope); (c) the agent monitor issues in `agent-harbor/issues/2026-09-28-agent-monitor-*` (logs). If the operator means something else (a not-yet-created repo?), it does not exist locally.
- **agent-harbor subtrees**: `specs/` 3.8M tok, `milestones/` 4.6M tok, `platform/specs` 1.5M tok, `issues/` 314K tok, `docs/` 1.16M tok (research/ 531K, contributors/ 144K, 10 SEC review reports), `ah-lib/` ~230K tok (workflows 53K, skills 40K, specs 34K, guides 32K, review-agents 25K), `agent-harbor-public/` 3.9MB on disk (its `ah-lib/` copy, 155K tok, is a published mirror that DIFFERS from `ah-lib/`; `agent-harbor-public/docs` is 3.6K tok). I cannot see the agent-harbor clustering output (not yet written when I looked), so I propose `ah-architecture-and-security-model`, `ah-security-review-reports` and `ah-lib-workflows-and-skills` with an explicit overlap warning. `platform/` (also `~/ah/dev/platform`) is assumed covered by the agent-harbor agent.
- **Uncovered repos with reviewable specs** (35 clusters below, 3.6M tok total bundled): isonim-pm (9 clusters, the largest uncovered spec corpus), codetracer product repos (native recorder, native backend, CI, DAP/testing, python recorder, audits, satellites), blocktracer, aztec-avm-runtime, io-mon, grip-stdlib-research, test-certificates, DemoVideoScript/GuiAssert/TermAssert, gosti, reproos, website design system, nim-shm libs.
- **Excluded categories (stale/logs/generated)**: `*.milestones.org` / `*.status.org` (e.g. isonim-pm milestones 1.77M tok; GuiAssert Planned-Work milestones 437K tok; codetracer-native-backend tests/lang-support 390K), `issues/` dirs, `research/` evidence dirs, `scratchpad/campaign` logs, repomix dumps (`grip-stdlib-research/repomix`, 280K), `visual-review-brief.md` generated briefs (blocktracer 130K, reproos 5K), `isonim-platform/local-dev/SEAM-REGISTER.md` (109K register), `test-baseline-reds.md` (104K), vendored upstream trees (`aztec-avm-runtime/upstream` 3.1M, `reference`), and forks.
- **Spec amendments / stale warnings**: `codetracer-ci/LEGACY_ARCHITECTURE.md` (pre-rewrite, stale); `codetracer/docs/book/src` duplicates `docs/book-isonim/content` (old mdBook copy); the `AUDIT-CTFS-2026-05.md` set is a May-2026 snapshot; `isonim-email-patterns.md`/`isonim-email-rendering-rules.md` are ~40-70 tok stubs; `~/m/manager` copies of test-certificates-spec/-pm repos may lag their remotes.

## Cluster proposals

### isonim-core-framework-and-renderers

- **repo**: isonim-pm (+isonim-tui, isonim-gpui docs)
- **rationale / expert persona**: Senior UI-framework architect (Solid/Svelte/React-Native-level): reviews IsoNim core reactivity, isomorphic rendering, routing/server functions, HMR, renderer bindings and nginx SSR for soundness and platform parity.
- **est_tokens**: 136,357
- **seams**: isonim-editor, isonim-platform-control-plane, codetracer-trace-format (ct-record), reprobuild (nim-everywhere toolchain)
- **notes**: Spec repo is isonim-pm (formerly isonim-specs); product repo isonim (478K tok of docs is mostly contributors/ scorecards/audits and vendored textual refs: skip). spec/Testing/ (~85K tok, ~75 tiny qualification amendments) is deliberately excluded: status-like corrections, not design. milestones/ (1.77M tok), research/ (1.37M, evidence logs) and issues/ (326K) are status/evidence, not review targets.
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
  - `/Users/zahary/m/dev/isonim-pm/spec/IsoNim.md`
- **files** (32):
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-reactive-core.md` (3,732)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-component-layer.md` (2,132)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-cross-platform-architecture.md` (4,897)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-routing-server-functions.md` (18,457)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-viewmodel-testing.md` (7,183)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-delegated-event-clear-design.md` (2,412)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-tailwind.md` (3,087)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-tui.md` (8,264)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-gpui-window-decorations.md` (6,006)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-nginx.md` (19,153)
  - `/Users/zahary/m/dev/isonim-pm/spec/Hot-Module-Reload-Host-Interop.md` (3,069)
  - `/Users/zahary/m/dev/isonim-pm/spec/Hot-Module-Reload-Native.md` (8,435)
  - `/Users/zahary/m/dev/isonim-pm/spec/Hot-Module-Reload.md` (7,728)
  - `/Users/zahary/m/dev/isonim-pm/spec/nim-everywhere-Async-Fork.md` (6,153)
  - `/Users/zahary/m/dev/isonim-pm/spec/nim-everywhere-Time-Facade.md` (3,249)
  - `/Users/zahary/m/dev/isonim-pm/guides/Authoring-IsoNim-Projects.md` (6,237)
  - `/Users/zahary/m/dev/isonim-tui/docs/animation.md` (703)
  - `/Users/zahary/m/dev/isonim-tui/docs/command-palette.md` (600)
  - `/Users/zahary/m/dev/isonim-tui/docs/debugging.md` (898)
  - `/Users/zahary/m/dev/isonim-tui/docs/dsl-pattern.md` (1,917)
  - `/Users/zahary/m/dev/isonim-tui/docs/getting-started.md` (753)
  - `/Users/zahary/m/dev/isonim-tui/docs/native-hot-reload.md` (1,890)
  - `/Users/zahary/m/dev/isonim-tui/docs/snapshot-testing.md` (924)
  - `/Users/zahary/m/dev/isonim-tui/docs/tcss-reference.md` (1,214)
  - `/Users/zahary/m/dev/isonim-tui/docs/theming.md` (1,076)
  - `/Users/zahary/m/dev/isonim-tui/docs/viewmodel.md` (858)
  - `/Users/zahary/m/dev/isonim-tui/docs/widgets.md` (1,660)
  - `/Users/zahary/m/dev/isonim-tui/docs/workers.md` (540)
  - `/Users/zahary/m/dev/isonim-tui/FEATURE_PARITY.md` (2,010)
  - `/Users/zahary/m/dev/isonim-gpui/docs/gpui-api-analysis.md` (4,851)
  - `/Users/zahary/m/dev/isonim-gpui/docs/gpui-pin.md` (2,908)
  - `/Users/zahary/m/dev/isonim-gpui/docs/shim-design.md` (3,352)

### isonim-editor

- **repo**: isonim-pm
- **rationale / expert persona**: Design-tool/visual-editor architect: reviews the IsoNim Editor spec (scene graph, preview, design-system model, compliance checks, provenance).
- **est_tokens**: 109,436
- **seams**: isonim-core-framework-and-renderers, isonim-ct-record-and-boundary-recording, agent-harbor (Editor-Local-Agent-Harbor milestones)
- **notes**: isonim-editor.md alone is ~90K tokens. Editor milestones (Editor-\*.milestones.org in isonim-pm/milestones) are status logs, excluded.
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
  - `/Users/zahary/m/dev/isonim-pm/spec/IsoNim.md`
- **files** (7):
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-editor.md` (90,240)
  - `/Users/zahary/m/dev/isonim-pm/spec/Design-System-Model.md` (4,553)
  - `/Users/zahary/m/dev/isonim-pm/spec/Design-Provenance.md` (1,803)
  - `/Users/zahary/m/dev/isonim-pm/spec/Editor-Compliance-Check.md` (4,541)
  - `/Users/zahary/m/dev/isonim-pm/spec/Preview-Sizing-And-Zoom.md` (3,702)
  - `/Users/zahary/m/dev/isonim-pm/spec/Live-Playback-Stories.md` (1,742)
  - `/Users/zahary/m/dev/isonim-pm/spec/Async-Demo-Story.md` (2,853)

### isonim-ct-record-and-boundary-recording

- **repo**: isonim-pm
- **rationale / expert persona**: Record/replay and observability engineer: reviews how IsoNim apps are recorded into CodeTracer traces (adapter design) and the experiments/boundary-recording model (determinism, clocks, fetch, storage).
- **est_tokens**: 175,045
- **seams**: codetracer-trace-format-spec, codetracer-specs, isonim-core-framework-and-renderers
- **notes**: Slightly above the 150K target (175K); split at the two files if a single bundle is too large (adapter design 142K / experiments 33K). research/2026-10-25..28-\* dirs hold the supporting evidence (not bundled).
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
  - `/Users/zahary/m/dev/isonim-pm/spec/IsoNim.md`
- **files** (2):
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-ct-record-adapter-design.md` (142,382)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-experiments-and-boundary-recording.md` (32,663)

### isonim-email

- **repo**: isonim-pm
- **rationale / expert persona**: Email-rendering/deliverability specialist: reviews the HTML-email DSL, rendering rules, capture/test strategy and API.
- **est_tokens**: 144,192
- **seams**: isonim-core-framework-and-renderers, isonim-platform-control-plane
- **notes**: isonim-email-patterns.md and isonim-email-rendering-rules.md are ~40-70 token stubs (likely pointer files): confirm whether content moved. The email milestones file is 1.06M bytes of status log (excluded).
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
- **files** (5):
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-email-api.md` (26,956)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-email.md` (36,058)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-email-capture.md` (81,063)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-email-patterns.md` (71)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-email-rendering-rules.md` (41)

### isonim-blog-and-libraries

- **repo**: isonim-pm
- **rationale / expert persona**: Backend/web-platform engineer: reviews the blog product spec and the shared libraries (auth, composer, content pipeline, virtual stream, PG outbox, faststreams PG output).
- **est_tokens**: 89,032
- **seams**: isonim-core-framework-and-renderers, isonim-platform-control-plane, isonim-forum-product
- **notes**: Library specs are short and security-sensitive (isonim-auth, nim-pg-outbox): worth a dedicated security pass.
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
- **files** (7):
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-blog.md` (44,842)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/isonim-auth.md` (12,632)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/isonim-composer.md` (5,229)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/isonim-content-pipeline.md` (6,795)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/isonim-virtual-stream.md` (7,237)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/nim-faststreams-pg-output.md` (3,603)
  - `/Users/zahary/m/dev/isonim-pm/spec/libraries/nim-pg-outbox.md` (8,691)

### isonim-platform-control-plane

- **repo**: isonim-pm + isonim-platform
- **rationale / expert persona**: PaaS/control-plane architect (multi-tenant hosting, build service, billing/metering, detection and evidence): reviews the platform control plane, tenancy and architecture.
- **est_tokens**: 133,782
- **seams**: isonim-platform-threat-models-and-launch, metacraft-specs (billing/identity API), reprobuild-pm (build service), infra
- **notes**: control-plane.md is ~97K tokens on its own. isonim-platform status files (milestones/isonim-platform-\*.status.org) are logs, excluded.
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
- **files** (5):
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-control-plane.md` (97,127)
  - `/Users/zahary/m/dev/isonim-pm/spec/IsoNim-Platform-Architecture.md` (5,725)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-platform-tenancy.md` (14,686)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-platform-detection-and-evidence.md` (11,346)
  - `/Users/zahary/m/dev/isonim-pm/spec/isonim-cross-platform-architecture.md` (4,897)

### isonim-platform-threat-models-and-launch

- **repo**: isonim-pm + isonim-platform
- **rationale / expert persona**: Cloud-security architect: reviews the per-component threat models against the deployment architecture and launch decisions.
- **est_tokens**: 86,423
- **seams**: isonim-platform-control-plane, infra, runquota
- **notes**: Excluded as logs/registers: isonim-platform/specs/Isonim-Com-Launch.milestones.org (142K), isonim-platform/local-dev/SEAM-REGISTER.md (109K, a generated-looking register), isonim-platform/specs/Marketing/\* (marketing, not design).
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-control-plane.md`
- **files** (13):
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/README.md` (10,930)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/app-worker-sandbox/Threat-Model.md` (3,548)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/cells/Threat-Model.md` (6,416)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/control-plane-api/Threat-Model.md` (10,196)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/edge/Threat-Model.md` (5,059)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/extension-runner/Threat-Model.md` (6,594)
  - `/Users/zahary/m/dev/isonim-pm/isonim-platform-threat-models/journal/Threat-Model.md` (4,002)
  - `/Users/zahary/m/dev/isonim-platform/specs/Deployment-Architecture.md` (15,023)
  - `/Users/zahary/m/dev/isonim-platform/specs/Isonim-Com-Launch.decisions.md` (13,004)
  - `/Users/zahary/m/dev/isonim-platform/specs/m8-codetracer-integration.md` (2,273)
  - `/Users/zahary/m/dev/isonim-platform/specs/m9-codetracer-live-debugging.md` (3,558)
  - `/Users/zahary/m/dev/isonim-platform/specs/m10-self-healing-operations.md` (3,645)
  - `/Users/zahary/m/dev/isonim-platform/nix/roles/README.md` (2,170)

### isonim-forum-product

- **repo**: isonim-pm (pilot-projects/isonim-forum)
- **rationale / expert persona**: Community-platform product architect (Discourse-class forums): reviews forum product spec, URL schema, tenant creation/admin, themes/extensions, migration/importers.
- **est_tokens**: 155,951
- **seams**: isonim-forum-data-and-threat-model, isonim-platform-control-plane, isonim-blog-and-libraries
- **notes**: IsoNim-Forum.milestones.org and 2026-10-02-isonim-forum-prerequisites.milestones.org (570K/620K tok) are status logs, excluded. isonim-forum repo checkout is absent locally (only the stub exists in ~/m/manager).
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
- **files** (6):
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/IsoNim-Forum.md` (87,897)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/URL-Schema.md` (15,782)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Forum-Creation-and-Admin.md` (26,267)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Themes-and-Extensions.md` (11,978)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Data-Migration-and-Importers.md` (8,820)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Discourse-Parity-Inventory.md` (5,205)

### isonim-forum-data-and-threat-model

- **repo**: isonim-pm (pilot-projects/isonim-forum)
- **rationale / expert persona**: Database and application-security engineer: reviews the forum schema (66K tokens) against its threat model.
- **est_tokens**: 104,698
- **seams**: isonim-forum-product, isonim-platform-threat-models-and-launch
- **notes**:
- **primer**:
  - `/Users/zahary/m/dev/isonim-pm/AGENTS.md`
  - `/Users/zahary/m/dev/isonim-pm/README.md`
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/IsoNim-Forum.md`
- **files** (2):
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Database-Schema.md` (66,472)
  - `/Users/zahary/m/dev/isonim-pm/pilot-projects/isonim-forum/Threat-Model.md` (38,226)

### demovideoscript-and-assert-tooling

- **repo**: DemoVideoScript-pm + GuiAssert-pm + TermAssert-pm + GuiAssert
- **rationale / expert persona**: Test-automation / media-tooling architect: reviews the scenario format that drives UI tests, docs captures and demo videos across terminal/GUI/browser backends, plus the GuiAssert and TermAssert qualification specs.
- **est_tokens**: 70,525
- **seams**: isonim-pm (TermAssert moved here 2026-10-10), codetracer-marketing, reprobuild-pm
- **notes**: The -pm repos and the DemoVideoScript*repos are missing from ~/m/dev; files come from the sibling workspace ~/m/manager (verify freshness: git log in each). Excluded: GuiAssert/Planned-Work/*.milestones.org (360K+45K+32K tok, status logs), the ~45 GuiAssert-pm/TermAssert-pm/DemoVideoScript-pm issues, and the ~25 spec/Testing amendments. The four DemoVideoScript backend adapters and eight GuiAssert-\* vendor plugins have only README/AGENTS (~3K tok each).
- **primer**:
  - `/Users/zahary/m/manager/DemoVideoScript-pm/README.md`
  - `/Users/zahary/m/manager/DemoVideoScript-pm/AGENTS.md`
- **files** (14):
  - `/Users/zahary/m/manager/DemoVideoScript-pm/spec/DemoVideoScript-Format.md` (21,515)
  - `/Users/zahary/m/manager/DemoVideoScript-pm/spec/DemoVideoStudio-Editor.md` (7,616)
  - `/Users/zahary/m/manager/DemoVideoScript-pm/spec/Proposal-Multiple-Clients.md` (3,496)
  - `/Users/zahary/m/manager/DemoVideoScript-pm/spec/Proposal-Outside-Actions.md` (1,539)
  - `/Users/zahary/m/manager/DemoVideoScript-pm/milestones/DemoVideoScript.milestones.org` (14,909)
  - `/Users/zahary/m/manager/GuiAssert-pm/spec/Testing/GuiAssert-Desktop-Environments.md` (3,343)
  - `/Users/zahary/m/manager/GuiAssert-pm/spec/Testing/GuiAssert-Four-Commercial-Provider-Qualification.md` (2,163)
  - `/Users/zahary/m/manager/GuiAssert-pm/milestones/GuiAssert-DemoVideo.milestones.org` (2,430)
  - `/Users/zahary/m/manager/GuiAssert-pm/milestones/GuiAssert-Desktop-Environments.milestones.md` (1,234)
  - `/Users/zahary/m/manager/TermAssert-pm/milestones/TermAssert.milestones.org` (5,694)
  - `/Users/zahary/m/manager/TermAssert-pm/spec/Testing/TermAssert-Windows-IPC.md` (1,315)
  - `/Users/zahary/m/manager/TermAssert-pm/spec/Testing/TermAssertClient-Windows-Named-Pipe-Transport.md` (1,604)
  - `/Users/zahary/m/dev/GuiAssert/README.md` (995)
  - `/Users/zahary/m/dev/GuiAssert/Planned-Work/Vision-Understanding.md` (2,666)

### test-certificates-standard

- **repo**: test-certificates-spec + test-certificates-tools
- **rationale / expert persona**: Supply-chain / attestation standards editor (in-toto, Sigstore, git-notes transport background): reviews the vendor-neutral test-certificate record format, canonical payload, signing/verification and transport.
- **est_tokens**: 66,894
- **seams**: reprobuild-specs (repro test/certify, push gate), runquota, metacraft-dev-guidelines (CI policy)
- **notes**: Checkout absent from ~/m/dev; sibling ~/m/manager copy is dated 2026-11-16 (check for newer remote). The ~100 vectors/\*\*/pins.md files (~30K tok) are test-vector pin descriptions: bundle only if the review should check vectors against the spec.
- **primer**:
  - `/Users/zahary/m/manager/test-certificates-spec/README.md`
  - `/Users/zahary/m/manager/test-certificates-spec/AGENTS.md`
- **files** (12):
  - `/Users/zahary/m/manager/test-certificates-spec/Standard.md` (6,417)
  - `/Users/zahary/m/manager/test-certificates-spec/Canonical-Payload.md` (3,330)
  - `/Users/zahary/m/manager/test-certificates-spec/Content-Id.md` (3,192)
  - `/Users/zahary/m/manager/test-certificates-spec/Verification.md` (3,977)
  - `/Users/zahary/m/manager/test-certificates-spec/Transport.md` (8,352)
  - `/Users/zahary/m/manager/test-certificates-spec/Conformance.md` (5,873)
  - `/Users/zahary/m/manager/test-certificates-spec/Tooling.md` (6,094)
  - `/Users/zahary/m/manager/test-certificates-spec/vectors/README.md` (10,843)
  - `/Users/zahary/m/manager/test-certificates-spec/tools/README.md` (1,519)
  - `/Users/zahary/m/manager/test-certificates-tools/docs/contributors/architecture.md` (7,498)
  - `/Users/zahary/m/manager/test-certificates-tools/docs/contributors/releasing.md` (836)
  - `/Users/zahary/m/manager/test-certificates-tools/docs/users/README.md` (8,957)

### io-mon-and-stackable-hooks

- **repo**: io-mon (+wslock-io-mon worktree, nim-stackable-hooks, stackable-hooks-macos-tools)
- **rationale / expert persona**: OS-internals engineer (syscall interposition, DYLD/LD_PRELOAD, Windows detours; strace/eBPF/ptrace comparisons): reviews loss-freedom of the event transport, interest filtering, evidence scope and hook-stacking design.
- **est_tokens**: 80,389
- **seams**: reprobuild-specs (monitor shim, depfile format), runquota, nim-shm-shared-memory-libraries, codetracer-native-recorder-design
- **notes**: This is the closest thing to "ah-mon": there is no repo, spec or file named ah-mon/AH-Mon anywhere in the workspaces (see markdown report). wslock-io-mon is a worktree of io-mon (same origin), not a repo in repos/ - not bundled separately. docs/site/content/_duplicates usage.md in short form (skipped); io-mon/issues (31K tok) and research/ are logs. nim-stackable-hooks CHANGELOG and docs/mfw0-_/mfw3-\* (monkey-patch inventory, migration blockers) are migration status notes, excluded.
- **primer**:
  - `/Users/zahary/m/dev/io-mon/AGENTS.md`
  - `/Users/zahary/m/dev/io-mon/README.md`
  - `/Users/zahary/m/dev/io-mon/docs/contributors/architecture.md`
- **files** (16):
  - `/Users/zahary/m/dev/io-mon/docs/contributors/building-and-testing.md` (6,104)
  - `/Users/zahary/m/dev/io-mon/docs/contributors/event-interest-filter.md` (10,279)
  - `/Users/zahary/m/dev/io-mon/docs/contributors/event-transport-and-loss-freedom.md` (9,852)
  - `/Users/zahary/m/dev/io-mon/docs/contributors/evidence-scope.md` (6,023)
  - `/Users/zahary/m/dev/io-mon/docs/contributors/shim-build-policy.md` (3,706)
  - `/Users/zahary/m/dev/io-mon/docs/cases/dlopen-runpath-transparency.md` (2,881)
  - `/Users/zahary/m/dev/io-mon/docs/cases/linux-library-load-observation.md` (2,120)
  - `/Users/zahary/m/dev/io-mon/docs/usage.md` (17,680)
  - `/Users/zahary/m/dev/io-mon/tests/windows/README.md` (3,732)
  - `/Users/zahary/m/dev/nim-stackable-hooks/README.md` (705)
  - `/Users/zahary/m/dev/nim-stackable-hooks/docs/compilation-settings.md` (2,212)
  - `/Users/zahary/m/dev/nim-stackable-hooks/docs/contributors/architecture.md` (1,480)
  - `/Users/zahary/m/dev/nim-stackable-hooks/docs/contributors/platform-primitives.md` (2,738)
  - `/Users/zahary/m/dev/nim-stackable-hooks/docs/windows-borrowed-call-deadline.md` (5,745)
  - `/Users/zahary/m/dev/nim-stackable-hooks/docs/windows-wow64-injection.md` (3,336)
  - `/Users/zahary/m/manager/stackable-hooks-macos-tools/README.md` (1,788)

### nim-shm-shared-memory-libraries

- **repo**: nim-shm-gset + nim-shm-lease (+nim-shm-queue stub)
- **rationale / expert persona**: Lock-free concurrency / formal-verification reviewer (memory models, CRDTs, lease protocols): reviews the shared-memory G-Set and multi-dimensional lease reservation designs and their verification write-ups.
- **est_tokens**: 69,815
- **seams**: runquota, io-mon-and-stackable-hooks
- **notes**: READMEs are the only documents (no spec/ dir); nim-shm-queue README is a 312-token stub. Verification READMEs are test/proof logs but contain the invariants.
- **primer**:
- **files** (5):
  - `/Users/zahary/m/dev/nim-shm-gset/README.md` (10,043)
  - `/Users/zahary/m/dev/nim-shm-gset/verification/README.md` (15,361)
  - `/Users/zahary/m/dev/nim-shm-lease/README.md` (17,329)
  - `/Users/zahary/m/dev/nim-shm-lease/verification/README.md` (26,769)
  - `/Users/zahary/m/dev/nim-shm-queue/README.md` (312)

### gosti-vm-harness-and-hypervisor-probes

- **repo**: gosti (dir vm-harness) + hypervisor-primitive-probes
- **rationale / expert persona**: Virtualization engineer (Tart/UTM/Hyper-V/libvirt/Incus/KVM/HVF/WHPX): reviews the cross-platform VM lifecycle abstraction, per-backend notes, guest recipes and hypervisor primitive matrix.
- **est_tokens**: 30,442
- **seams**: reprobuild-pm (Sovereign-CI-Fleet-And-GOSTI-Substrate milestones), ah-vm-image-templates, infra
- **notes**: gosti is checked out at ~/m/dev/vm-harness (pre-rename path). hypervisor-primitive-probes only exists in ~/m/manager.
- **primer**:
  - `/Users/zahary/m/dev/vm-harness/AGENTS.md`
  - `/Users/zahary/m/dev/vm-harness/README.md`
- **files** (16):
  - `/Users/zahary/m/dev/vm-harness/docs/design.md` (10,080)
  - `/Users/zahary/m/dev/vm-harness/docs/m4-libvirt.md` (2,272)
  - `/Users/zahary/m/dev/vm-harness/docs/per-backend-notes/README.md` (202)
  - `/Users/zahary/m/dev/vm-harness/docs/per-backend-notes/hyperv-snapshot-benchmarks.md` (2,224)
  - `/Users/zahary/m/dev/vm-harness/docs/per-backend-notes/incus.md` (2,295)
  - `/Users/zahary/m/dev/vm-harness/guest-recipes/README.md` (132)
  - `/Users/zahary/m/dev/vm-harness/guest-recipes/windows-arm-base/README.md` (3,285)
  - `/Users/zahary/m/dev/vm-harness/guest-recipes/windows-x64-base/README.md` (2,242)
  - `/Users/zahary/m/dev/vm-harness/guest-recipes/windows-x64-base/cloudbase-init-golden.md` (2,555)
  - `/Users/zahary/m/dev/vm-harness/golden-outputs/m10-cross-backend-matrix/README.md` (1,020)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/MATRIX.md` (428)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/PRIMITIVES.md` (1,390)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/README.md` (780)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/linux-kvm/README.md` (476)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/macos-hvf/README.md` (573)
  - `/Users/zahary/m/manager/hypervisor-primitive-probes/windows-whpx/README.md` (482)

### grip-stdlib-catalog-core-io

- **repo**: grip-stdlib-research
- **rationale / expert persona**: Standard-library designer (Rust std/Zig/Go/Swift/Nim comparisons; verified-systems-language perspective): reviews the module catalog for foundations, memory, collections, bytestreams, io, text, serialization, reflection, diagnostics.
- **est_tokens**: 76,391
- **seams**: grip-specs (language spec), grip-stdlib-catalog-runtime-numerics, turing-db-specs
- **notes**: Research scratchpad, not normative; modules/ (885K tok of per-module stubs), refs/ (1.1M tok of peer-stdlib upstream refs) and repomix/ (280K, generated) are excluded. grip-lang and grip-lang-pre-bootstrap hold only a ~1K-token README each (no specs; the specs are in grip-pm=grip-specs, covered elsewhere).
- **primer**:
  - `/Users/zahary/m/dev/grip-stdlib-research/README.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/IMPLEMENTATION-AGENT-GUIDE.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/grip-idioms.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/target-capabilities.md`
- **files** (11):
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/bytestreams.md` (3,643)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/collections.md` (7,079)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/core.md` (4,737)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/diagnostics.md` (6,323)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/foundations.md` (4,178)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/higher-level.md` (6,832)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/io.md` (11,014)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/memory.md` (6,422)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/reflection.md` (9,052)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/serialization.md` (10,307)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/text.md` (6,801)

### grip-stdlib-catalog-runtime-numerics

- **repo**: grip-stdlib-research
- **rationale / expert persona**: Systems/runtime engineer (concurrency, process, networking, time, numerics, DB): reviews the second half of the catalog.
- **est_tokens**: 80,744
- **seams**: grip-stdlib-catalog-core-io, grip-specs, reprobuild-specs (process/sandbox)
- **notes**: Same exclusions as the core-io cluster.
- **primer**:
  - `/Users/zahary/m/dev/grip-stdlib-research/README.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/IMPLEMENTATION-AGENT-GUIDE.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/grip-idioms.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/target-capabilities.md`
- **files** (10):
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/README.md` (2,050)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/analytical-data.md` (3,992)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/concurrency.md` (12,906)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/database.md` (6,536)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/networking.md` (4,102)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/numerics.md` (16,036)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/process.md` (9,758)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/time.md` (9,267)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/verification.md` (8,942)
  - `/Users/zahary/m/dev/grip-stdlib-research/catalog/web-security-identity-messaging.md` (7,152)

### grip-stdlib-handoffs-themes-platform

- **repo**: grip-stdlib-research
- **rationale / expert persona**: Language-implementation project reviewer: checks the M73-M97 research handoffs, cross-cutting themes, platform maps and planning notes for consistency with the catalog and the grip milestones.
- **est_tokens**: 141,001
- **seams**: grip-specs milestones M73-M98, grip-stdlib-catalog-\*
- **notes**: Handoffs are task-handoff briefs (status-like) - lower review value than the catalog; themes/platform-maps are the substantive part.
- **primer**:
  - `/Users/zahary/m/dev/grip-stdlib-research/README.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/IMPLEMENTATION-AGENT-GUIDE.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/grip-idioms.md`
  - `/Users/zahary/m/dev/grip-stdlib-research/target-capabilities.md`
- **files** (21):
  - `/Users/zahary/m/dev/grip-stdlib-research/M73-M74-Bootstrap-Research-Handoff.md` (2,802)
  - `/Users/zahary/m/dev/grip-stdlib-research/M73L-Research-Handoff.md` (2,346)
  - `/Users/zahary/m/dev/grip-stdlib-research/M73W-M74T-M74W-Complete-Bootstrap-Research-Handoff.md` (4,458)
  - `/Users/zahary/m/dev/grip-stdlib-research/M75-M76-M98-Final-Release-Research-Handoff.md` (4,588)
  - `/Users/zahary/m/dev/grip-stdlib-research/M87-Research-Handoff.md` (2,540)
  - `/Users/zahary/m/dev/grip-stdlib-research/M90-Research-Handoff.md` (3,100)
  - `/Users/zahary/m/dev/grip-stdlib-research/M91-Research-Handoff.md` (8,114)
  - `/Users/zahary/m/dev/grip-stdlib-research/M92-Research-Handoff.md` (11,276)
  - `/Users/zahary/m/dev/grip-stdlib-research/M93-Research-Handoff.md` (5,820)
  - `/Users/zahary/m/dev/grip-stdlib-research/M94-Research-Handoff.md` (12,213)
  - `/Users/zahary/m/dev/grip-stdlib-research/M95-Research-Handoff.md` (8,120)
  - `/Users/zahary/m/dev/grip-stdlib-research/M96-Research-Handoff.md` (8,372)
  - `/Users/zahary/m/dev/grip-stdlib-research/M97-Research-Handoff.md` (6,009)
  - `/Users/zahary/m/dev/grip-stdlib-research/themes/common-themes.md` (18,515)
  - `/Users/zahary/m/dev/grip-stdlib-research/themes/dotnet-native-coverage-audit.md` (1,544)
  - `/Users/zahary/m/dev/grip-stdlib-research/themes/inventory.md` (16,197)
  - `/Users/zahary/m/dev/grip-stdlib-research/platform-maps/README.md` (1,440)
  - `/Users/zahary/m/dev/grip-stdlib-research/platform-maps/scientific-library-proposals.md` (9,497)
  - `/Users/zahary/m/dev/grip-stdlib-research/platform-maps/scientific-library-research-tracks.md` (7,143)
  - `/Users/zahary/m/dev/grip-stdlib-research/platform-inventories/README.md` (977)
  - `/Users/zahary/m/dev/grip-stdlib-research/planning/README.md` (5,923)

### native-recorder-sip-on-record-design

- **repo**: codetracer-native-recorder
- **rationale / expert persona**: Binary-translation/emulation and macOS internals expert (SIP, dyld shared cache, Apple ETE/ARM trace, rr-class record/replay): reviews one very large design for recording SIP-protected macOS processes.
- **est_tokens**: 176,172
- **seams**: codetracer-trace-format-spec, codetracer-specs (MCR/native replay), native-recorder-core-design
- **notes**: Single 176K-token file - the design is long enough to warrant its own campaign; consider a section-wise split if the reviewer cannot take it in one prompt.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-native-recorder/AGENTS.md`
  - `/Users/zahary/m/dev/codetracer-native-recorder/README.md`
- **files** (1):
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/design-instruction0-sip-on-record.md` (176,172)

### native-recorder-core-design

- **repo**: codetracer-native-recorder
- **rationale / expert persona**: Record/replay systems engineer (rr, Pernosco, UndoDB): reviews the MCR native recorder design: fixed caps, emulator/dlopen model, memory Merkle, thread-pointer, request spans, benchmarking methodology and macOS/Windows platform cases.
- **est_tokens**: 153,741
- **seams**: native-recorder-sip-on-record-design, native-recorder-windows-design, codetracer-trace-format-spec, io-mon-and-stackable-hooks
- **notes**: Excluded: docs/test-baseline-reds.md (104K, a status log of red tests), docs/benchmark-series-retraction.md (retraction notice), tests/dotnet-poc/MR-M2-INVESTIGATION.md (90K investigation log).
- **primer**:
  - `/Users/zahary/m/dev/codetracer-native-recorder/AGENTS.md`
  - `/Users/zahary/m/dev/codetracer-native-recorder/README.md`
  - `/Users/zahary/m/dev/codetracer-native-recorder/HANDOFF.md`
- **files** (20):
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/design-emulator-dlopen-model.md` (1,965)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/design-replay-guest-environment.md` (1,984)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/design-shared-thread-pointer-threads.md` (5,160)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/record-side-fixed-caps.md` (26,879)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/mcr-founding-memory-merkle.md` (4,894)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/native-request-spans.md` (2,096)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/recorder-syscall-sites.md` (2,650)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/m49-corpus-phase1.md` (5,074)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/m49-gl-gap-analysis.md` (3,877)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/m49-phase2-design.md` (2,443)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/macos-recorder-internal-mmap-reconstruction.md` (1,937)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/case-macos-arm64-intra-libsystem-zone-residual.md` (35,395)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/ab-measurement-methodology.md` (21,514)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/foundation-stabilization.milestones.md` (13,300)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/issue-ctfs-member-names-and-empty-boundary-mem.md` (1,711)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_events/docs/apple-ete-live-decode-RE.md` (12,484)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_emulator/benchmarks/README.md` (2,193)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_emulator/src/ct_emulator/shell/README.md` (2,763)
  - `/Users/zahary/m/dev/codetracer-native-recorder/packaging/macos/README.md` (2,529)
  - `/Users/zahary/m/dev/codetracer-native-recorder/AUDIT-CTFS-2026-05.md` (2,884)

### native-recorder-windows-design

- **repo**: codetracer-native-recorder
- **rationale / expert persona**: Windows internals expert (NT syscalls, ALPC/NtConnectPort, TEB/PEB, NLS sections, allocation guards): reviews the Windows native-recorder determinism and completion-record docs.
- **est_tokens**: 65,451
- **seams**: native-recorder-core-design, io-mon-and-stackable-hooks
- **notes**: Many small per-syscall design notes; review for a consistent completion/authority model.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-native-recorder/AGENTS.md`
- **files** (23):
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-allocation-guard-lifetimes.md` (1,912)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-bootstrap-atomic-placement.md` (3,220)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-dotnet-toolchain-matrix.md` (2,233)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-extended-allocation-guards.md` (3,956)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-feature-section-handle-reuse.md` (2,765)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-merkle-owner-conformance.md` (3,173)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-nls-initialize-completion.md` (2,571)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-nls-section-completion.md` (2,512)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-nls-section-size.md` (2,102)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-ntconnectport-completion.md` (4,748)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-ntconnectport-failure-extent.md` (6,450)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-process-tls-completion.md` (2,305)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-registry-open-completion.md` (2,457)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-rtl-random-execution.md` (10,961)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-stage0-worker-factory-probe.md` (1,073)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-teb-object-authority.md` (4,028)
  - `/Users/zahary/m/dev/codetracer-native-recorder/docs/windows-worker-factory-multiring.md` (1,308)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/README-windows-apc-context-capture.md` (962)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/README-windows-apc-submission.md` (1,000)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/README-windows-record-publication.md` (1,492)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/windows_apc_ring_probe.md` (789)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/windows_stage0_apc_probe.md` (1,580)
  - `/Users/zahary/m/dev/codetracer-native-recorder/ct_interpose/tools/windows_stage0_delay_probe.md` (1,845)

### native-backend-replay-design

- **repo**: codetracer-native-backend
- **rationale / expert persona**: Debugger-backend architect (rr/WinDbg TTD/Delve, value rendering, NatVis): reviews TTD/rr shared domain model, value-handling and loader architecture, cross-repo testing and Delve/NatVis integration designs.
- **est_tokens**: 103,325
- **seams**: codetracer-specs, codetracer-trace-format-spec, native-recorder-core-design
- **notes**: Excluded: tests/lang-support/_.status.org (21 per-language status logs, ~390K tok), legacy/ (80K), libs/ (vendored delve/rr docs). Core docs here are .md only; docs/_.status.org (TTD 26K, TTD-Tracepoint-Emulation 27K, multi-process-debugging 26K, cross-language 13K, delve 15K, runtime-types gaps 12K) are included if matched by the \*.md glob only - add them if you want the design-bearing status files.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-native-backend/README.md`
- **files** (27):
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/cross-repo-testing.md` (6,241)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/dbgeng-api-surface.md` (646)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/delve-integration-research.md` (8,624)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/how-to-address-pre-commit-issues.md` (492)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/natvis-development-milestones.md` (10,128)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/natvis-integration-design.md` (3,244)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/rr-ttd-shared-domain-model.md` (10,129)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/shared-test-utilities-audit.md` (2,774)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/stabilizing-the-rr-test-suite-after-the-windows-port.md` (1,461)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-backend-contract-env.md` (674)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-capability-matrix.md` (1,001)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-integration-mapping.md` (437)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-replay-sdk-exploration.md` (1,461)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-replay-sdk-exports.md` (850)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/ttd-tracepoint-emulation-spec.md` (2,442)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-c-cpp.md` (5,378)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-cross-language-analysis.md` (4,345)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-implementation-guidelines.md` (10,928)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-nim.md` (3,875)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-pascal.md` (2,318)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-handling-rust.md` (3,207)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-loader-architecture.md` (4,671)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/value-rendering-frontend-guide.md` (7,058)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/windows-ttd-release-runbook.md` (2,178)
  - `/Users/zahary/m/dev/codetracer-native-backend/docs/windows-ttd-roadmap.md` (2,107)
  - `/Users/zahary/m/dev/codetracer-native-backend/tasks.md` (6,476)
  - `/Users/zahary/m/dev/codetracer-native-backend/upstream-bugs/CLAUDE.md` (168)

### codetracer-ci-rewrite-architecture

- **repo**: codetracer-ci
- **rationale / expert persona**: SaaS backend architect (CI/replay-sharing service: Postgres/TigerBeetle schema, HTTP API, auth, billing/Stripe, metrics): reviews the CI rewrite target architecture and contracts.
- **est_tokens**: 120,777
- **seams**: codetracer-specs (Observability platform), metacraft-specs (API/billing), isonim-platform-control-plane
- **notes**: LEGACY_ARCHITECTURE.md describes the pre-rewrite system (stale; excluded). sprints/ (68K) and tasks/ (46K) are work logs, excluded. replay-share-links-status.md is a status note.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-ci/README.md`
  - `/Users/zahary/m/dev/codetracer-ci/COMPONENT_ARCHITECTURE.md`
- **files** (52):
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/01-overview/context-and-goals.md` (1,348)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/01-overview/current-state-review.md` (1,247)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/01-overview/glossary.md` (1,057)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/01-overview/roadmap.md` (2,470)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/02-architecture/module-boundaries.md` (1,420)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/02-architecture/target-architecture.md` (4,066)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/03-domain-model/domain-model.md` (2,946)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/03-domain-model/postgres-schema.md` (5,627)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/03-domain-model/tigerbeetle-schema.md` (2,517)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/04-apis-events/api-contract.md` (4,684)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/04-apis-events/http-api.md` (10,080)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/04-apis-events/message-contracts.md` (2,521)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/04-apis-events/stripe-integration-details.md` (1,613)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/auth-identity.md` (2,346)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/error-handling-and-logging.md` (693)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/networking-proxy.md` (2,175)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/runtime-containers.md` (989)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/storage.md` (654)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/05-cross-cutting/usage-metrics.md` (3,127)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-dev-workflow/local-development-setup.md` (3,922)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-dev-workflow/persistence-troubleshooting.md` (3,316)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/README.md` (730)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/auth.md` (2,157)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/design-system.md` (2,386)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/desktop-client.md` (2,595)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/frontend-dev-guide.md` (1,701)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/navigation-and-projects.md` (2,286)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/navigation-and-projects.status.md` (3,405)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/organizations.md` (1,812)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/overview.md` (1,336)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/public-and-errors.md` (688)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/replays.md` (1,201)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/routing-and-layout.md` (1,396)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/traces-and-sharing.md` (1,954)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/06-frontend-ui/ui-building-blocks.md` (860)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/observability/m38-status.md` (1,293)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/observability/request-panel-ux-contract.md` (1,996)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/add-shard.md` (2,027)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/ctfs-dual-write.md` (1,504)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/ctfs-production-cutover.md` (2,366)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/ctfs-read-cutover.md` (1,957)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/diagnose-degraded-shard.md` (1,299)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/print-backends.md` (1,303)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/rebalance-tenant.md` (1,189)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/rebuild-shard-from-replica.md` (1,006)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/operations/remove-shard.md` (1,098)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/task-writing-guide.md` (2,399)
  - `/Users/zahary/m/dev/codetracer-ci/REPOSITORY_LAYOUT.md` (5,093)
  - `/Users/zahary/m/dev/codetracer-ci/docs/implementation-guide-replay-sharing.md` (3,102)
  - `/Users/zahary/m/dev/codetracer-ci/docs/implementation-plan-replay-sharing.md` (2,185)
  - `/Users/zahary/m/dev/codetracer-ci/docs/r2-storage-implementation-plan.md` (2,211)
  - `/Users/zahary/m/dev/codetracer-ci/docs/homeostate/SEAM-REGISTER.md` (5,407)

### codetracer-ci-deployment-ops

- **repo**: codetracer-ci
- **rationale / expert persona**: SRE / NixOS operator: reviews deployment strategy, reference architectures, NFS/Lustre cluster storage, NixOS module options, single-server deployment and autoscaling verification.
- **est_tokens**: 112,319
- **seams**: infra, nixos-modules, reprobuild-specs
- **notes**: deployment-infrastructure.status.org (26K) is a status log, excluded. nixos-module-options.md may be generated from the module (verify).
- **primer**:
  - `/Users/zahary/m/dev/codetracer-ci/README.md`
- **files** (18):
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/ci-cd-pipeline.md` (1,105)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/deployment-strategy.md` (10,691)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/local-demo-vm.md` (1,392)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/local-testing-strategy.md` (4,269)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/nixos-deployment.md` (7,648)
  - `/Users/zahary/m/dev/codetracer-ci/rewrite-docs/09-ops-ci/onprem-bootstrap.md` (1,223)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/autoscaling-e2e-verification.md` (2,945)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/cluster-deployment-nfs.md` (13,804)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/lustre-client-nixos.md` (4,141)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/nixos-deployment-guide.md` (8,709)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/reference-architectures.md` (14,196)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deployment/single-server-deployment.md` (10,439)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deploy/aws-access.md` (750)
  - `/Users/zahary/m/dev/codetracer-ci/docs/deploy/aws-bringup.md` (2,363)
  - `/Users/zahary/m/dev/codetracer-ci/docs/nixos-module-options.md` (10,593)
  - `/Users/zahary/m/dev/codetracer-ci/DEPLOYMENT_INFRASTRUCTURE_PLAN.md` (11,053)
  - `/Users/zahary/m/dev/codetracer-ci/nix/portable-artifacts-and-reprobuild.plan.md` (3,513)
  - `/Users/zahary/m/dev/codetracer-ci/nix/modules/codetracer-ci-rewrite/README.md` (3,479)

### codetracer-product-dap-and-testing

- **repo**: codetracer (product repo)
- **rationale / expert persona**: Debugger-protocol engineer (DAP, language servers, test frameworks): reviews the DAP dialect and transport, ct-test orchestration and test-framework research, open-dir plan, Windows porting plan.
- **est_tokens**: 121,773
- **seams**: codetracer-specs, codetracer-trace-format-spec, codetracer-python-recorder-design
- **notes**: windows-porting-initiative-status.md (14K) is a status log and is excluded; dependabot-triage-2026-09.md and CHANGELOG.md excluded; docs/book/src duplicates docs/book-isonim/content (the book is being migrated to isonim-docs: skip the old copy). .repro/ holds build-tool-store changelogs (junk).
- **primer**:
  - `/Users/zahary/m/dev/codetracer/AGENTS.md`
  - `/Users/zahary/m/dev/codetracer/README.md`
- **files** (47):
  - `/Users/zahary/m/dev/codetracer/src/db-backend/spec_dap/spec_dap.md` (34,123)
  - `/Users/zahary/m/dev/codetracer/src/frontend/viewmodel/backend/dap_dialect.md` (9,140)
  - `/Users/zahary/m/dev/codetracer/ct-dap.md` (2,626)
  - `/Users/zahary/m/dev/codetracer/docs/windows-dap-transport-adr.md` (1,757)
  - `/Users/zahary/m/dev/codetracer/docs/ct-test-run-orchestration-design.md` (1,817)
  - `/Users/zahary/m/dev/codetracer/docs/ct-test-support-matrix.md` (2,557)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/ada-aunit-fallback.md` (204)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/assembly-executable-fallback.md` (187)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/cpp-catch2.md` (593)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/cpp-ctest.md` (428)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/cpp-googletest.md` (624)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/crystal-spec.md` (306)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/d-unittest-dub.md` (302)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/fortran-pfunit-fallback.md` (229)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/go-test.md` (376)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/js-jest.md` (1,904)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/js-node-test.md` (1,835)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/js-playwright.md` (1,490)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/js-vitest.md` (1,603)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/julia-test-fallback.md` (296)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/lean-fixture-fallback.md` (200)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/nim-unittest.md` (2,510)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/odin-fixture-fallback.md` (199)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/pascal-fpcunit-fallback.md` (251)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/python-pytest.md` (2,234)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/python-unittest.md` (1,773)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/ruby-minitest.md` (1,801)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/ruby-rspec.md` (2,025)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/rust-libtest.md` (2,466)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/smart-contract-vm-harnesses.md` (2,453)
  - `/Users/zahary/m/dev/codetracer/src/ct_test/framework_research/v-fixture-fallback.md` (175)
  - `/Users/zahary/m/dev/codetracer/PLAN_OPEN_DIR.md` (14,022)
  - `/Users/zahary/m/dev/codetracer/ct-host-heartbeat-and-idle-timeout-implementation-plan.md` (1,793)
  - `/Users/zahary/m/dev/codetracer/0005-python-recorder-db-backend-integration.md` (2,097)
  - `/Users/zahary/m/dev/codetracer/docs/core.md` (1,996)
  - `/Users/zahary/m/dev/codetracer/docs/system.md` (2,416)
  - `/Users/zahary/m/dev/codetracer/docs/search.md` (1,521)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/build_systems.md` (713)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/building_docs.md` (248)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/contributing.md` (467)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/ct_cli.md` (6,377)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/environment_variables.md` (738)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/logs.md` (1,369)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/mcp-tools.md` (1,723)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/origin-kinds.md` (2,180)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/recorders.md` (5,308)
  - `/Users/zahary/m/dev/codetracer/docs/book-isonim/content/reference/troubleshooting.md` (303)

### codetracer-python-recorder-design

- **repo**: codetracer-python-recorder
- **rationale / expert persona**: CPython internals / sys.monitoring engineer: reviews recorder design docs, ADRs, trace filters and value capture.
- **est_tokens**: 99,472
- **seams**: codetracer-trace-format-spec, codetracer-specs
- **notes**: Implementation-plan/.status.md files in design-docs are work plans; ADRs and value-capture.md/design-001.md are the design core. .archive/ is stale.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-python-recorder/README.md`
- **files** (63):
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/US0028 - Configurable Python trace filters.md` (4,175)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0001-file-level-single-responsibility.md` (1,407)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0002-function-level-srp.md` (1,505)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0003-test-suite-governance.md` (1,578)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0004-error-handling-policy.md` (2,314)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0005-python-recorder-db-backend-integration.md` (2,092)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0006-codetracer-python-recorder-pypi-release.md` (1,536)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0007-io-capture.md` (1,111)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0008-line-aware-io-capture.md` (1,434)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0009-configurable-trace-filters.md` (2,383)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0010-codetracer-python-recorder-benchmarking.md` (1,293)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0011-codetracer-architecture-refactor.md` (1,722)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0012-balanced-call-stack-events.md` (2,281)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0013-reliable-module-name-derivation.md` (1,116)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0014-module-call-event-naming.md` (1,457)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0015-balanced-toplevel-lifecycle-and-trace-gating.md` (1,990)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0016-module-name-resolution-via-globals-name.md` (983)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/adr/0017-recorder-exit-code-policy.md` (1,065)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/balanced-call-stack-events-implementation-plan.md` (1,984)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/balanced-call-stack-events-implementation-plan.status.md` (978)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/capture-output-implementation-plan.md` (1,162)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/code-object.md` (1,525)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-architecture-refactor-implementation-plan.md` (2,439)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-architecture-refactor-implementation-plan.status.md` (4,642)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-architecture-refactor-milestone-4-retrospective.md` (620)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-python-benchmarking-implementation-plan.md` (1,324)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-python-recorder-pypi-release-checklist.md` (569)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-python-recorder-pypi-release-implementation-plan.md` (1,209)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-python-recorder-pypi-release-implementation-plan.status.md` (578)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/codetracer-python-recorder-release-operations.md` (826)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/configurable-trace-filters-implementation-plan.md` (2,731)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/configurable-trace-filters-implementation-plan.status.md` (1,797)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/design-001.md` (4,052)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/error-handling-implementation-plan.md` (2,266)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/error-handling-implementation-plan.status.md` (1,341)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/file-level-srp-refactor-plan.md` (1,983)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/file-level-srp-refactor-plan.status.md` (408)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/function-level-srp-refactor-plan.md` (1,892)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/function-level-srp-refactor-plan.status.md` (683)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/io-capture-line-proxy-implementation-plan.md` (1,439)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/io-capture-line-proxy-implementation-plan.status.md` (1,014)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/module-call-event-naming-implementation-plan.md` (1,715)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/module-call-event-naming-implementation-plan.status.md` (611)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/module-name-resolution-deep-review.md` (1,774)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/module-name-resolution-globals-implementation-plan.md` (1,136)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/module-name-resolution-globals-implementation-plan.status.md` (707)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/only-real-filenames.md` (1,693)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/py-api-001.md` (674)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/python-recorder-db-backend-implementation-plan.md` (1,069)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/python-recorder-db-backend-implementation-plan.status.md` (273)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/recorder-exit-code-policy-implementation-plan.md` (1,209)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/recorder-exit-code-policy-implementation-plan.status.md` (324)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/reliable-module-name-derivation-implementation-plan.md` (1,131)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/reliable-module-name-derivation-implementation-plan.status.md` (393)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/test-design-001.md` (856)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/test-suite-coverage-plan.md` (1,731)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/test-suite-coverage-plan.status.md` (197)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/test-suite-improvement-plan.md` (1,882)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/test-suite-improvement-plan.status.md` (384)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/toplevel-exit-and-trace-gating-implementation-plan.md` (2,144)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/toplevel-exit-and-trace-gating-implementation-plan.status.md` (790)
  - `/Users/zahary/m/dev/codetracer-python-recorder/design-docs/value-capture.md` (6,108)
  - `/Users/zahary/m/dev/codetracer-python-recorder/AUDIT-CTFS-2026-05.md` (3,742)

### codetracer-recorders-ctfs-audits

- **repo**: 20+ codetracer-\*-recorder repos
- **rationale / expert persona**: Cross-implementation conformance auditor: reviews the May-2026 CTFS (trace container) audits of every recorder for consistent findings against the trace-format spec.
- **est_tokens**: 102,574
- **seams**: codetracer-trace-format-spec, codetracer-specs
- **notes**: Audit snapshot dated 2026-05-02; findings may be stale vs. current recorders (python/native audits live in their own clusters). One file per recorder, very uniform.
- **primer**:
  - `/Users/zahary/m/dev/codetracer-trace-format-spec/README.md`
- **files** (18):
  - `/Users/zahary/m/dev/codetracer-cairo-recorder/AUDIT-CTFS-2026-05.md` (6,267)
  - `/Users/zahary/m/dev/codetracer-cardano-recorder/AUDIT-CTFS-2026-05.md` (5,021)
  - `/Users/zahary/m/dev/codetracer-circom-recorder/AUDIT-CTFS-2026-05.md` (10,421)
  - `/Users/zahary/m/dev/codetracer-evm-recorder/AUDIT-CTFS-2026-05.md` (3,820)
  - `/Users/zahary/m/dev/codetracer-flow-recorder/AUDIT-CTFS-2026-05.md` (5,681)
  - `/Users/zahary/m/dev/codetracer-fuel-recorder/AUDIT-CTFS-2026-05.md` (6,410)
  - `/Users/zahary/m/dev/codetracer-js-recorder/AUDIT-CTFS-2026-05.md` (2,473)
  - `/Users/zahary/m/dev/codetracer-leo-recorder/AUDIT-CTFS-2026-05.md` (7,632)
  - `/Users/zahary/m/dev/codetracer-miden-recorder/AUDIT-CTFS-2026-05.md` (6,099)
  - `/Users/zahary/m/dev/codetracer-move-recorder/AUDIT-CTFS-2026-05.md` (5,244)
  - `/Users/zahary/m/dev/codetracer-php-recorder/AUDIT-CTFS-2026-05.md` (5,207)
  - `/Users/zahary/m/dev/codetracer-polkavm-recorder/AUDIT-CTFS-2026-05.md` (7,311)
  - `/Users/zahary/m/dev/codetracer-ruby-recorder/AUDIT-CTFS-2026-05.md` (1,706)
  - `/Users/zahary/m/dev/codetracer-shell-recorders/AUDIT-CTFS-2026-05.md` (5,772)
  - `/Users/zahary/m/dev/codetracer-solana-recorder/AUDIT-CTFS-2026-05.md` (4,677)
  - `/Users/zahary/m/dev/codetracer-ton-recorder/AUDIT-CTFS-2026-05.md` (7,846)
  - `/Users/zahary/m/dev/codetracer-wasm-recorder/AUDIT-CTFS-2026-05.md` (5,491)
  - `/Users/zahary/m/dev/codetracer-wasmi-recorder/AUDIT-CTFS-2026-05.md` (5,492)

### codetracer-recorder-satellites

- **repo**: codetracer-wasm-recorder, wasm-instrumenter, beam/js/ruby/shell recorders, launcher, verno, tracing-formats-benchmarks
- **rationale / expert persona**: Polyglot tooling reviewer: reviews the smaller recorder/tool docs (wazero-fork rationale, BEAM/JS recorder docs, launcher packaging and size caps, Verno/Noir verification, trace-format benchmarks).
- **est_tokens**: 134,866
- **seams**: codetracer-trace-format-spec, codetracer-specs, codetracer-recorders-ctfs-audits
- **notes**: Heterogeneous bundle; split by repo if needed. wasm-recorder is a wazero fork: only AGENTS.md/RATIONALE.md/specs.md are CodeTracer-specific (site/ docs are upstream). tracing-formats-benchmarks/results (95K tok) are generated outputs, excluded; the remaining ~12 recorder repos (cairo, cardano, circom, evm, flow, fuel, leo, miden, move, php, polkavm, solana, ton) have only README + AUDIT docs.
- **primer**:
- **files** (57):
  - `/Users/zahary/m/dev/codetracer-wasm-recorder/AGENTS.md` (12,517)
  - `/Users/zahary/m/dev/codetracer-wasm-recorder/RATIONALE.md` (21,436)
  - `/Users/zahary/m/dev/codetracer-wasm-recorder/README.md` (2,158)
  - `/Users/zahary/m/dev/codetracer-wasm-recorder/site/content/specs.md` (2,009)
  - `/Users/zahary/m/dev/codetracer-wasm-instrumenter/AGENTS.md` (2,347)
  - `/Users/zahary/m/dev/codetracer-wasm-instrumenter/README.md` (347)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/README.md` (433)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/cli.md` (963)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/ctfs-output.md` (1,163)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/known-limitations.md` (2,200)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/launch-targets.md` (4,482)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/manifest-schema.md` (523)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/mix-integration.md` (843)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/module-filters.md` (720)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/rebar3-integration.md` (316)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/source-maps.md` (632)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/docs/web-request-spans.md` (1,596)
  - `/Users/zahary/m/dev/codetracer-beam-recorder/AGENTS.md` (524)
  - `/Users/zahary/m/dev/codetracer-js-recorder/docs/origin-instrumentation.md` (1,605)
  - `/Users/zahary/m/dev/codetracer-js-recorder/docs/web-request-spans.md` (1,766)
  - `/Users/zahary/m/dev/codetracer-js-recorder/AGENTS.md` (1,100)
  - `/Users/zahary/m/dev/codetracer-launcher/AGENTS.md` (1,698)
  - `/Users/zahary/m/dev/codetracer-launcher/README.md` (1,336)
  - `/Users/zahary/m/dev/codetracer-launcher/docs/contributors/architecture.md` (1,101)
  - `/Users/zahary/m/dev/codetracer-launcher/docs/m10-acceptance-procedure.md` (1,760)
  - `/Users/zahary/m/dev/codetracer-launcher/docs/publishing.md` (1,693)
  - `/Users/zahary/m/dev/codetracer-launcher/docs/recorder-packaging.md` (4,223)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/README.md` (986)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/composer/README.md` (226)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/hex/README.md` (296)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/npm/README.md` (153)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/pypi/README.md` (156)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/recorder-templates/README.md` (2,218)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/recorder-workflow-overrides/README.md` (494)
  - `/Users/zahary/m/dev/codetracer-launcher/packaging/rubygems/README.md` (124)
  - `/Users/zahary/m/dev/verno/docs/src/README.md` (678)
  - `/Users/zahary/m/dev/verno/docs/src/SUMMARY.md` (162)
  - `/Users/zahary/m/dev/verno/docs/src/additional_features.md` (521)
  - `/Users/zahary/m/dev/verno/docs/src/getting_started.md` (655)
  - `/Users/zahary/m/dev/verno/docs/src/limitations.md` (1,508)
  - `/Users/zahary/m/dev/verno/docs/src/machine_readable_reports.md` (1,162)
  - `/Users/zahary/m/dev/verno/docs/src/specification_syntax.md` (1,229)
  - `/Users/zahary/m/dev/verno/docs/src/specifications/README.md` (136)
  - `/Users/zahary/m/dev/verno/docs/src/specifications/ghost_functions.md` (530)
  - `/Users/zahary/m/dev/verno/docs/src/specifications/pre_and_postconditions.md` (1,295)
  - `/Users/zahary/m/dev/verno/docs/src/specifications/quantifiers.md` (709)
  - `/Users/zahary/m/dev/verno/docs/src/specifications/recursion_and_loops.md` (484)
  - `/Users/zahary/m/dev/verno/docs/src/unconstrained_support.md` (712)
  - `/Users/zahary/m/dev/verno/conformance/codetracer-payload/PROVENANCE.md` (2,501)
  - `/Users/zahary/m/dev/tracing-formats-benchmarks/AGENTS.md` (3,307)
  - `/Users/zahary/m/dev/tracing-formats-benchmarks/BENCHMARKING.md` (3,716)
  - `/Users/zahary/m/dev/tracing-formats-benchmarks/REPORT.md` (16,134)
  - `/Users/zahary/m/dev/tracing-formats-benchmarks/docs/cas-and-chunk-dict-experiments.md` (11,564)
  - `/Users/zahary/m/dev/tracing-formats-benchmarks/docs/vortex-research.md` (4,107)
  - `/Users/zahary/m/dev/codetracer-ruby-recorder/README.md` (2,322)
  - `/Users/zahary/m/dev/codetracer-trace-format-nim/README.md` (784)
  - `/Users/zahary/m/dev/codetracer-trace-format-nim/AGENTS.md` (4,487)

### blocktracer-explorer-and-pipeline

- **repo**: blocktracer
- **rationale / expert persona**: Blockchain-explorer and data-pipeline architect: reviews chain capture, data contract, production data plane, desktop continuity, explorer components and deployment.
- **est_tokens**: 145,209
- **seams**: codetracer-specs (BlockTracer threat model, prestate-ledger gate), aztec-avm-runtime-core-design, blocksense-specs, codetracer-trace-format-spec
- **notes**: Excluded: tools/visual-review-brief.md (130K, generated review brief), .claude/worktrees/_(665K, duplicated agent worktrees), reviews/rounds (UI review round logs). The ~25 bt-_/blocktracer-\* sibling dirs in ~/m/dev are worktrees of this repo.
- **primer**:
  - `/Users/zahary/m/dev/blocktracer/AGENTS.md`
  - `/Users/zahary/m/dev/blocktracer/README.md`
- **files** (20):
  - `/Users/zahary/m/dev/blocktracer/DEPLOY.md` (7,791)
  - `/Users/zahary/m/dev/blocktracer/docs/CHAIN-CAPTURE.md` (18,798)
  - `/Users/zahary/m/dev/blocktracer/docs/DESIGN-DIVERGENCES-WEB.md` (11,085)
  - `/Users/zahary/m/dev/blocktracer/docs/DESKTOP-CONTINUITY.md` (13,027)
  - `/Users/zahary/m/dev/blocktracer/docs/EXPLORER-COMPONENTS.md` (7,802)
  - `/Users/zahary/m/dev/blocktracer/docs/EXPLORER-TINT.md` (7,591)
  - `/Users/zahary/m/dev/blocktracer/docs/FRAME-ANCHORS-AND-SEEKING.md` (1,639)
  - `/Users/zahary/m/dev/blocktracer/docs/High-Mem-Server-Development.md` (5,245)
  - `/Users/zahary/m/dev/blocktracer/docs/NOIR-COVERAGE.md` (3,416)
  - `/Users/zahary/m/dev/blocktracer/docs/NOIR-RECORDER-DEFECTS.md` (4,330)
  - `/Users/zahary/m/dev/blocktracer/docs/PRODUCTION-DATA-PLANE.md` (4,658)
  - `/Users/zahary/m/dev/blocktracer/docs/Publish-Rehearsal.md` (2,851)
  - `/Users/zahary/m/dev/blocktracer/docs/Reader-Block-Access-Restructure.md` (886)
  - `/Users/zahary/m/dev/blocktracer/docs/Replay-Toolchain-Artifacts.md` (3,401)
  - `/Users/zahary/m/dev/blocktracer/docs/WEB-IDE-RESEMBLANCE.md` (2,793)
  - `/Users/zahary/m/dev/blocktracer/docs/data-contract.md` (6,713)
  - `/Users/zahary/m/dev/blocktracer/conformance-kit/README.md` (3,824)
  - `/Users/zahary/m/dev/blocktracer/reviews/QUEUED-DECISIONS.md` (26,022)
  - `/Users/zahary/m/dev/blocktracer/tools/capture/README.md` (5,427)
  - `/Users/zahary/m/dev/blocktracer/tools/journeys/README.md` (7,905)

### aztec-avm-runtime-core-design

- **repo**: aztec-avm-runtime
- **rationale / expert persona**: ZK-VM/Aztec protocol and wasm-runtime engineer: reviews the trace ABI, reactor, writer seam, boundary/join shapes, world state and nested-call model for the AVM-to-CodeTracer trace pipeline.
- **est_tokens**: 90,716
- **seams**: codetracer-trace-format-spec, blocktracer-explorer-and-pipeline, aztec-avm-runtime-private-and-browser
- **notes**: CAMPAIGN-BRIEF.md is 62K tokens (primer, counted separately). Excluded: REUSE-INVENTORY.md (58K inventory), DRIFT.md (31K drift ledger), PROVENANCE/PINS (bookkeeping), scratchpad/campaign (per-milestone impl/review logs, 322K tok), upstream/ (3.1M tok vendored Aztec), reference/ (historical Aztec protocol specs copy).
- **primer**:
  - `/Users/zahary/m/dev/aztec-avm-runtime/AGENTS.md`
  - `/Users/zahary/m/dev/aztec-avm-runtime/README.md`
  - `/Users/zahary/m/dev/aztec-avm-runtime/CAMPAIGN-BRIEF.md`
- **files** (11):
  - `/Users/zahary/m/dev/aztec-avm-runtime/TRACE-ABI.md` (12,190)
  - `/Users/zahary/m/dev/aztec-avm-runtime/REACTOR-ABI.md` (9,294)
  - `/Users/zahary/m/dev/aztec-avm-runtime/WRITER-SEAM.md` (20,595)
  - `/Users/zahary/m/dev/aztec-avm-runtime/BOUNDARY-SHAPE.md` (8,850)
  - `/Users/zahary/m/dev/aztec-avm-runtime/JOIN-SHAPE.md` (4,311)
  - `/Users/zahary/m/dev/aztec-avm-runtime/WORLD-STATE.md` (5,874)
  - `/Users/zahary/m/dev/aztec-avm-runtime/NESTED-CALLS.md` (4,899)
  - `/Users/zahary/m/dev/aztec-avm-runtime/SOURCE-MAPPING.md` (7,530)
  - `/Users/zahary/m/dev/aztec-avm-runtime/CARRY-LEDGER.md` (4,842)
  - `/Users/zahary/m/dev/aztec-avm-runtime/BOTH-HALVES.md` (3,556)
  - `/Users/zahary/m/dev/aztec-avm-runtime/FALLBACK.md` (8,770)

### aztec-avm-runtime-private-and-browser

- **repo**: aztec-avm-runtime
- **rationale / expert persona**: Wallet/PXE and browser-runtime engineer: reviews private execution/trace, wallet boundary, local history, node host and browser packaging/gating.
- **est_tokens**: 63,937
- **seams**: aztec-avm-runtime-core-design, blocktracer-explorer-and-pipeline
- **notes**:
- **primer**:
  - `/Users/zahary/m/dev/aztec-avm-runtime/AGENTS.md`
  - `/Users/zahary/m/dev/aztec-avm-runtime/README.md`
- **files** (11):
  - `/Users/zahary/m/dev/aztec-avm-runtime/PRIVATE-EXECUTION.md` (8,605)
  - `/Users/zahary/m/dev/aztec-avm-runtime/PRIVATE-TRACE.md` (4,764)
  - `/Users/zahary/m/dev/aztec-avm-runtime/WALLET-BOUNDARY.md` (5,585)
  - `/Users/zahary/m/dev/aztec-avm-runtime/DEV-WALLET.md` (4,891)
  - `/Users/zahary/m/dev/aztec-avm-runtime/LOCAL-HISTORY.md` (5,649)
  - `/Users/zahary/m/dev/aztec-avm-runtime/CHAIN-LOOP.md` (7,009)
  - `/Users/zahary/m/dev/aztec-avm-runtime/CONTRACT-DB.md` (5,379)
  - `/Users/zahary/m/dev/aztec-avm-runtime/NODE-HOST.md` (5,479)
  - `/Users/zahary/m/dev/aztec-avm-runtime/WORKER-NODE.md` (6,059)
  - `/Users/zahary/m/dev/aztec-avm-runtime/BROWSER-GATE.md` (3,757)
  - `/Users/zahary/m/dev/aztec-avm-runtime/BROWSER-PACKAGING.md` (6,757)

### reproos-product-docs

- **repo**: reproos (+reproos-web-site)
- **rationale / expert persona**: OS-image/installer engineer (NixOS/Fedora-style image building, TEE/attested images): reviews the ReproOS product repo docs: installer "anywhere" model, image metadata, container recipe, compatibility.
- **est_tokens**: 24,653
- **seams**: reprobuild-specs (ReproOS spec lives in reprobuild-pm), agent-harbor (ReproOS-Integration, AgentHarborOS), nixos-modules
- **notes**: No ~/m/dev checkout of reproos (the toml entry exists, checkout is not present); newest copy found is ~/ah/voice-campaign/reproos (branch voice-campaign, 2026-10-29); ~/m/ro-ah/reproos is older. tools/visual-review-brief.md is a generated brief (remove if undesired).
- **primer**:
  - `/Users/zahary/ah/voice-campaign/reproos/README.md`
- **files** (12):
  - `/Users/zahary/ah/voice-campaign/reproos/AGENTS.md` (7,562)
  - `/Users/zahary/ah/voice-campaign/reproos/docs/anywhere-compatibility.md` (1,041)
  - `/Users/zahary/ah/voice-campaign/reproos/docs/anywhere.md` (5,057)
  - `/Users/zahary/ah/voice-campaign/reproos/docs/image-metadata.md` (1,197)
  - `/Users/zahary/ah/voice-campaign/reproos/recipes/reproos-container/README.md` (1,850)
  - `/Users/zahary/ah/voice-campaign/reproos/recipes/reproos-image/README.md` (218)
  - `/Users/zahary/ah/voice-campaign/reproos/recipes/reproos-iso/README.md` (203)
  - `/Users/zahary/ah/voice-campaign/reproos/tools/visual-review-brief.md` (1,279)
  - `/Users/zahary/m/reprobuild-website-work/reproos-web-site/AGENTS.md` (1,257)
  - `/Users/zahary/m/reprobuild-website-work/reproos-web-site/DEPLOY.md` (713)
  - `/Users/zahary/m/reprobuild-website-work/reproos-web-site/README.md` (174)
  - `/Users/zahary/m/reprobuild-website-work/reproos-web-site/_DESIGN-RULES.md` (4,098)

### website-design-system-and-sites

- **repo**: website-design-system, reprobuild-web-site, isonim-web-site, codetracer-design-system
- **rationale / expert persona**: Brand/design-systems lead: reviews the shared website design system, per-brand accents and the site specs for consistency.
- **est_tokens**: 19,561
- **seams**: isonim-pm (Marketing), reprobuild-pm (Marketing)
- **notes**: Marketing/design rather than engineering specs: low priority. isonim-web-site (42K tok of public docs: api/concepts/guides) lives only in ~/m/manager and is user documentation, not design.
- **primer**:
  - `/Users/zahary/m/manager/website-design-system/README.md`
- **files** (9):
  - `/Users/zahary/m/manager/website-design-system/shared.md` (3,199)
  - `/Users/zahary/m/manager/website-design-system/brands/_new-product.md` (249)
  - `/Users/zahary/m/manager/website-design-system/brands/codetracer.md` (3,060)
  - `/Users/zahary/m/manager/website-design-system/brands/reprobuild.md` (3,598)
  - `/Users/zahary/m/manager/website-design-system/brands/reproos.md` (944)
  - `/Users/zahary/m/dev/reprobuild-web-site/DEPLOY.md` (3,463)
  - `/Users/zahary/m/dev/reprobuild-web-site/README.md` (716)
  - `/Users/zahary/m/dev/codetracer-design-system/docs/DESIGN-DIVERGENCES.md` (3,979)
  - `/Users/zahary/m/dev/web-site-prototypes/README.md` (350)

### ah-architecture-and-security-model

- **repo**: agent-harbor (docs/)
- **rationale / expert persona**: Security reviewer / systems architect: reviews the component architecture, security model, threat model, sandbox-isolation testing and command-tracing integration design.
- **est_tokens**: 87,863
- **seams**: agent-harbor specs (Restricted-Sessions, Credential-Threat-Model, Sandboxing)
- **notes**: POSSIBLE OVERLAP with the agent-harbor clustering agent (scope "agent-harbor specs", probably specs/ and platform/specs/): confirm before launching. docs/ totals 1.16M tok; docs/research (531K) and AgentHarborFS-Overhead-Research-Log (83K) are logs, excluded. Component-Architecture.md may be stale relative to specs/.
- **primer**:
  - `/Users/zahary/ah/dev/agent-harbor/AGENTS.md`
- **files** (9):
  - `/Users/zahary/ah/dev/agent-harbor/docs/Component-Architecture.md` (42,970)
  - `/Users/zahary/ah/dev/agent-harbor/docs/Security-Model.md` (5,715)
  - `/Users/zahary/ah/dev/agent-harbor/docs/Security-Review-Threat-Model.md` (3,327)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M4-Command-Tracing-Integration-Design.md` (5,364)
  - `/Users/zahary/ah/dev/agent-harbor/docs/Sandbox-Isolation-Testing.md` (4,801)
  - `/Users/zahary/ah/dev/agent-harbor/docs/architecture/agent-integration-architecture.md` (6,271)
  - `/Users/zahary/ah/dev/agent-harbor/docs/Database-Migrations.md` (6,085)
  - `/Users/zahary/ah/dev/agent-harbor/docs/PostgreSQL-Deployment.md` (5,059)
  - `/Users/zahary/ah/dev/agent-harbor/docs/PostgreSQL-Backup-Recovery.md` (8,267)

### ah-security-review-reports

- **repo**: agent-harbor (docs/)
- **rationale / expert persona**: Application-security auditor: re-reviews the point-in-time M8-M16 security review reports for unresolved findings against the current code/specs.
- **est_tokens**: 99,854
- **seams**: ah-architecture-and-security-model
- **notes**: Point-in-time reports (M8-M16, some milestones missing: M15 present?) - stale by construction; useful only to check findings were closed. Lowest priority.
- **primer**:
  - `/Users/zahary/ah/dev/agent-harbor/docs/Security-Review-Threat-Model.md`
- **files** (9):
  - `/Users/zahary/ah/dev/agent-harbor/docs/M10-SEC-Security-Review-Report.md` (9,851)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M11-SEC-Security-Review-Report.md` (18,648)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M12-SEC-Security-Review-Report.md` (21,041)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M13-SEC-Security-Review-Report.md` (21,312)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M14-SEC-Security-Review-Report.md` (3,384)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M15-SEC-Security-Review-Report.md` (2,735)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M16-SEC-Security-Review-Report.md` (3,571)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M8-SEC-Security-Review-Report.md` (6,976)
  - `/Users/zahary/ah/dev/agent-harbor/docs/M9-SEC-Security-Review-Report.md` (12,335)

### ah-lib-workflows-and-skills

- **repo**: agent-harbor (ah-lib/)
- **rationale / expert persona**: Prompt/agent-workflow engineer: reviews the shipped agent library (workflows, roles, review agents, skills, guides, system prompts) for coherence and policy consistency.
- **est_tokens**: 154,654
- **seams**: agent-harbor specs, metacraft-dev-guidelines
- **notes**: Prompts/workflows, not design specs; value is in consistency review. agent-harbor-public/ah-lib is a published mirror that differs (155K tok): do not bundle both. ah-lib/workflows contains .ts alongside .md (only .md bundled).
- **primer**:
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/README.md`
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/AGENTS.md`
- **files** (73):
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/specs/Feature-Catalog.md` (3,395)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/specs/Issue-Files.md` (15,257)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/specs/Milestones-Files.md` (15,267)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/AI-Development-Guide.md` (4,201)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Authoring-Prose-For-Agents.md` (870)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Commercialization-And-Marketing-Playbook.md` (2,587)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Configuring-Issue-Filing.md` (3,444)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Content-Authoring-Guide.md` (9,090)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Iterative-Planning-Pattern.md` (2,571)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Recording-Issues.md` (2,554)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Spec-Driven-Development.md` (4,277)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Testing-Architecture.md` (841)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/guides/Visual-Design-Iteration.md` (1,363)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/agents/Implementation-Agent.md` (1,222)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/agents/Manager-Agent.md` (1,424)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Accessibility-Reviewer.md` (1,065)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Architecture-Layering-Reviewer.md` (1,458)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Code-Review-Agents-Overview.md` (3,698)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Compatibility-Policy-Reviewer.md` (940)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Concurrency-Reviewer.md` (909)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Corner-Cases-Reviewer.md` (1,145)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Dependency-Hygiene-Reviewer.md` (1,447)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Duplication-DRY-Reviewer.md` (1,165)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Goal-Adherence-Reviewer.md` (963)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Idioms-Conventions-Reviewer.md` (936)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Performance-Reviewer.md` (1,052)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Access-Control-Reviewer.md` (994)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Auth-Reviewer.md` (825)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Execution-Boundaries-Reviewer.md` (917)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Injection-Reviewer.md` (765)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Lifecycle-Reviewer.md` (762)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Reviewer.md` (2,529)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Security-Secrets-Reviewer.md` (858)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Shared-Review-Harness.md` (1,731)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/review-agents/Test-Integrity-Reviewer.md` (1,191)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Accounting-Operations.md` (2,720)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Agentic-Development-With-Agent-Harbor.md` (2,284)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Blind-Persona-Testing.md` (3,952)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Commercialization-Research.md` (1,344)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Design-First-Product-Development.md` (2,333)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Desktop-Automation.md` (2,282)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Figma-Wireframing.md` (1,961)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Logo-Design.md` (827)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Marketing-Operations.md` (2,163)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Onboard-Project-VM.md` (4,659)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/skills/Website-Prototyping.md` (787)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/README.md` (2,590)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/coherence-refinement.md` (579)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/commercialization-playbook.md` (1,912)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/feature-discovery-expand.md` (886)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/feature-discovery.md` (1,451)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/feature-elaboration.md` (396)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/manager-opaque-mode.md` (2,179)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/manager-transparent-mode.md` (1,453)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/market-research-competitive.md` (476)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/market-research-precedents.md` (427)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/marketing-ops-cycle.md` (530)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/milestone-format-cleanup.md` (502)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/milestone-plan-review.md` (522)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/milestone-planning.md` (1,896)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/persona-blind-test.md` (358)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/repo-init.md` (352)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/research-review.md` (396)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/spec-api.md` (263)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/spec-architecture.md` (273)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/spec-generation.md` (844)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/spec-prd.md` (381)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/subagent-feature-discovery.md` (3,403)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/subagent-milestone-execution.md` (3,290)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/subagent-plan-refinement.md` (3,304)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/workflows/subagent-spec-refinement.md` (4,525)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/AH-full-system-prompt.md` (1,696)
  - `/Users/zahary/ah/dev/agent-harbor/ah-lib/AH-lite-system-prompt.md` (714)

Total bundled across proposed clusters: 3,628,034 tokens.

## Repo table (all 214)

"doc tok" = md/org/rst bytes/4 excluding vendored/junk dirs (node_modules, .repro, .claude, upstream, refs, references, vendor, repomix); it is the whole repo, not the bundled subset. Covered-by names the clustering lane that handles it; the other lanes' output files had not appeared in the scratchpad when this was written (only clusters-blocksense-infra.\*), so lane assignment follows the task brief.

| repo                                         | reviewable specs |    doc tok | covered-by                                                                                                                                                                                                                                                                                         | local checkout (~/m/dev) | alt location / dir                                      | notes                                                                                                                                                                         |
| -------------------------------------------- | ---------------- | ---------: | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ | ------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 0install                                     | no               |      3,819 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/0install)                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| BuildXL                                      | no               |    307,636 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/buildxl)                     | upstream fork / vendored reference / third-party source                                                                                                                       |
| Claude-Skills-Governance-Risk-and-Compliance | no               |  1,275,516 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir grc-skills)                                        | third-party skill library (not our design)                                                                                                                                    |
| DemoVideoScript-GuiAssert                    | no               |        374 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoScript-GuiAssert                   | README only                                                                                                                                                                   |
| DemoVideoScript-Playwright                   | no               |        392 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoScript-Playwright                  | README only                                                                                                                                                                   |
| DemoVideoScript-TermAssert                   | no               |        360 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoScript-TermAssert                  | README only                                                                                                                                                                   |
| DemoVideoScript-WebDriverIO                  | no               |        382 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoScript-WebDriverIO                 | README only                                                                                                                                                                   |
| DemoVideoScript-pm                           | yes              |     64,312 | uncovered (cluster below): demovideoscript-and-assert-tooling                                                                                                                                                                                                                                      | no                       | ~/m/manager/DemoVideoScript-pm                          |                                                                                                                                                                               |
| DemoVideoScript                              | no               |        619 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoScript                             | README only; spec in DemoVideoScript-pm                                                                                                                                       |
| DemoVideoStudio                              | no               |        407 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/DemoVideoStudio                             | README only                                                                                                                                                                   |
| DendrETH                                     | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| GuiAssert-Did                                | no               |      2,481 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-ElevenLabs                         | no               |      3,086 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-HeyGen                             | no               |      3,198 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-MuseTalk                           | no               |      6,830 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-SadTalker                          | no               |      2,648 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-Synthesia                          | no               |      3,547 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-Tavus                              | no               |      3,444 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-Wav2Lip                            | no               |      3,646 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | small / README-level docs                                                                                                                                                     |
| GuiAssert-pm                                 | yes              |     38,260 | uncovered (cluster below): demovideoscript-and-assert-tooling                                                                                                                                                                                                                                      | no                       | ~/m/manager/GuiAssert-pm                                |                                                                                                                                                                               |
| GuiAssert                                    | yes              |     22,648 | uncovered (cluster below): demovideoscript-and-assert-tooling                                                                                                                                                                                                                                      | yes                      |                                                         |                                                                                                                                                                               |
| TermAssert-pm                                | yes              |     29,618 | uncovered (cluster below): demovideoscript-and-assert-tooling                                                                                                                                                                                                                                      | no                       | ~/m/manager/TermAssert-pm                               |                                                                                                                                                                               |
| TermAssert                                   | no               |      3,031 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README (3K); governed by TermAssert-pm                                                                                                                                        |
| TermAssertClient                             | no               |      1,446 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| accounting-blocksense                        | no               |     24,969 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/accounting-audit/accounting/blocksense              | private accounting ledgers/runbooks                                                                                                                                           |
| accounting-pm                                | no               |        620 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/accounting-audit/accounting/accounting-pm           | private accounting ledgers/runbooks                                                                                                                                           |
| accounting                                   | no               |     58,968 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/accounting-audit/accounting/metacraft               | private accounting ledgers/runbooks                                                                                                                                           |
| agent-driven-accounting                      | no               |     33,772 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/accounting-audit/accounting/agent-driven-accounting | private accounting ledgers/runbooks                                                                                                                                           |
| agent-harbor-pm                              | yes              |          0 | covered: agent-harbor clustering (scope: specs/, platform/specs; docs/ + ah-lib/ NOT confirmed - see ah-\* clusters here)                                                                                                                                                                          | no                       |                                                         |                                                                                                                                                                               |
| agent-harbor                                 | yes              |  6,843,299 | covered: agent-harbor clustering (scope: specs/, platform/specs; docs/ + ah-lib/ NOT confirmed - see ah-\* clusters here)                                                                                                                                                                          | yes                      | (dir ah/agent-harbor)                                   | ah docs/ and ah-lib/ clusters proposed here (ah-\*); verify overlap                                                                                                           |
| aiken                                        | no               |     24,200 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir metacraft-aiken-fork)                              | upstream fork / vendored reference / third-party source                                                                                                                       |
| awesome-claude-corporate-skills              | no               |    471,225 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | third-party skill library (not our design)                                                                                                                                    |
| aztec-avm-runtime                            | yes              |  1,086,758 | uncovered (cluster below): aztec-avm-runtime-core-design, aztec-avm-runtime-private-and-browser                                                                                                                                                                                                    | yes                      |                                                         |                                                                                                                                                                               |
| aztec-packages                               | no               |  3,352,596 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| blocktracer                                  | yes              |    440,033 | uncovered (cluster below): blocktracer-explorer-and-pipeline                                                                                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| cairo-corelib-vendor                         | no               |      7,579 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| castor                                       | no               |      1,376 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| claude-for-legal                             | no               |    727,086 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | third-party skill library (not our design)                                                                                                                                    |
| codemirror-collab                            | no               |        727 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer/refs/codemirror-collab           | upstream fork / vendored reference / third-party source                                                                                                                       |
| codemirror-commands                          | no               |      3,767 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer/refs/codemirror-commands         | upstream fork / vendored reference / third-party source                                                                                                                       |
| codemirror-state                             | no               |      3,083 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer/refs/codemirror-state            | upstream fork / vendored reference / third-party source                                                                                                                       |
| codemirror-view                              | no               |     20,714 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer/refs/codemirror-view             | upstream fork / vendored reference / third-party source                                                                                                                       |
| codetracer-agent-evals                       | no               |     13,511 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | eval harness docs (13K), skill + challenges; not design                                                                                                                       |
| codetracer-beam-recorder                     | yes              |     23,371 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-browser-extension                 | no               |     12,645 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 13K, mostly README/AGENTS                                                                                                                                                     |
| codetracer-cairo-recorder                    | yes              |      8,082 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-cardano-recorder                  | yes              |      6,077 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-ci                                | yes              |    587,999 | uncovered (cluster below): codetracer-ci-rewrite-architecture, codetracer-ci-deployment-ops                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-circom-recorder                   | yes              |     11,680 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-design-system                     | yes              |     12,344 | uncovered (cluster below): website-design-system-and-sites                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-engine-godot                      | no               |    148,652 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer-engine-godot                     | upstream fork / vendored reference / third-party source                                                                                                                       |
| codetracer-evm-recorder                      | yes              |      6,925 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-example-recordings                | no               |     13,237 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | fixtures docs (13K)                                                                                                                                                           |
| codetracer-flame-demo                        | no               |     17,411 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer-flame-demo                       | demo app (17K tok incl. scripts), not design                                                                                                                                  |
| codetracer-flame-server                      | no               |        427 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer-flame-server                     | tiny                                                                                                                                                                          |
| codetracer-flow-recorder                     | yes              |      7,957 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-fuel-recorder                     | yes              |      7,626 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-image-diff                        | no               |        532 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-js-recorder                       | yes              |     12,228 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-launcher                          | yes              |     29,353 | uncovered (cluster below): codetracer-recorder-satellites                                                                                                                                                                                                                                          | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-leo-recorder                      | yes              |      8,609 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-marketing                         | no               |     15,056 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | private video content/scenarios (15K)                                                                                                                                         |
| codetracer-miden-recorder                    | yes              |      7,570 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-move-recorder                     | yes              |      7,418 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-native-backend                    | yes              |    764,463 | uncovered (cluster below): native-backend-replay-design                                                                                                                                                                                                                                            | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-native-recorder                   | yes              |    630,953 | uncovered (cluster below): native-recorder-sip-on-record-design, native-recorder-core-design, native-recorder-windows-design                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-native-test-programs              | no               |        223 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-observability-cli                 | no               |      2,142 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-observability-e2e                 | no               |     11,057 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 11K tok of e2e docs                                                                                                                                                           |
| codetracer-observability-grafana             | no               |      4,710 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 5K tok                                                                                                                                                                        |
| codetracer-observability-jaeger              | no               |      3,957 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 4K tok                                                                                                                                                                        |
| codetracer-php-recorder                      | yes              |      7,224 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-pm                                | yes              | 15,074,050 | covered: codetracer-specs / codetracer-trace-format-spec clustering                                                                                                                                                                                                                                | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-polkavm-recorder                  | yes              |      8,960 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-private-recordings                | no               |      5,499 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | fixtures                                                                                                                                                                      |
| codetracer-python-recorder                   | yes              |    122,490 | uncovered (cluster below): codetracer-python-recorder-design                                                                                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-rr                                | no               |      6,688 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| codetracer-ruby-recorder                     | yes              |     15,032 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-shell-recorders                   | yes              |     10,383 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-snapshot-codecs                   | no               |        298 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-solana-recorder                   | yes              |      6,974 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-test-mirror                       | no               |      1,002 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-ton-recorder                      | yes              |      8,649 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-trace-format-conformance          | no               |      1,938 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/codetracer-trace-format-conformance         | 2K                                                                                                                                                                            |
| codetracer-trace-format-nim                  | yes              |     19,895 | uncovered (cluster below): codetracer-recorder-satellites                                                                                                                                                                                                                                          | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-trace-format-spec                 | yes              |    174,243 | covered: codetracer-specs / codetracer-trace-format-spec clustering                                                                                                                                                                                                                                | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-trace-format                      | no               |      4,238 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 4K README; spec is codetracer-trace-format-spec                                                                                                                               |
| codetracer-visual-replay-fixtures            | no               |         84 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-visual-replay                     | no               |        451 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| codetracer-vscode-extension                  | no               |      5,728 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 6K                                                                                                                                                                            |
| codetracer-wasm-instrumenter                 | yes              |      5,041 | uncovered (cluster below): codetracer-recorder-satellites                                                                                                                                                                                                                                          | yes                      |                                                         |                                                                                                                                                                               |
| codetracer-wasm-recorder                     | yes              |    127,067 | uncovered (cluster below): codetracer-recorders-ctfs-audits                                                                                                                                                                                                                                        | yes                      |                                                         |                                                                                                                                                                               |
| codetracer                                   | yes              |    443,269 | uncovered (cluster below): codetracer-product-dap-and-testing                                                                                                                                                                                                                                      | yes                      |                                                         |                                                                                                                                                                               |
| compiler                                     | no               |    221,628 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir miden-compiler)                                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| ctfs-poc                                     | no               |        476 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | tiny                                                                                                                                                                          |
| dendreth-lfs                                 | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| dendreth-pm                                  | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| dendreth-proofs-api                          | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| dvt-circuits                                 | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| dynamorio                                    | no               |      5,244 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| foundry                                      | no               |    105,269 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| fstar                                        | no               |    748,937 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| fuel-vm                                      | no               |     28,052 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| garm                                         | no               |     44,365 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| gosti                                        | yes              |     33,907 | uncovered (cluster below): gosti-vm-harness-and-hypervisor-probes                                                                                                                                                                                                                                  | yes                      | (dir vm-harness)                                        |                                                                                                                                                                               |
| grip-lang-pre-bootstrap                      | no               |      1,361 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README/AGENTS only; specs are in grip-pm                                                                                                                                      |
| grip-lang                                    | no               |      1,415 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only (1K tok); specs are in grip-pm                                                                                                                                    |
| grip-pm                                      | yes              | 14,325,395 | covered: grip-specs clustering                                                                                                                                                                                                                                                                     | yes                      | (dir grip-specs)                                        |                                                                                                                                                                               |
| grip-stdlib-research                         | yes              |  1,311,466 | uncovered (cluster below): grip-stdlib-catalog-core-io, grip-stdlib-catalog-runtime-numerics, grip-stdlib-handoffs-themes-platform                                                                                                                                                                 | yes                      |                                                         |                                                                                                                                                                               |
| hypervisor-primitive-probes                  | yes              |      4,131 | uncovered (cluster below): gosti-vm-harness-and-hypervisor-probes                                                                                                                                                                                                                                  | no                       | ~/m/manager/hypervisor-primitive-probes                 |                                                                                                                                                                               |
| infra                                        | yes              |    967,845 | covered: clusters-blocksense-infra                                                                                                                                                                                                                                                                 | yes                      |                                                         |                                                                                                                                                                               |
| io-mon                                       | yes              |    120,774 | uncovered (cluster below): io-mon-and-stackable-hooks                                                                                                                                                                                                                                              | yes                      |                                                         |                                                                                                                                                                               |
| isonim-android                               | no               |      1,881 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| isonim-cocoa                                 | no               |      1,436 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| isonim-docs                                  | no               |     26,456 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | public SSG docs site, 26K tok of short pages; user docs not design                                                                                                            |
| isonim-email                                 | no               |        634 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/isonim-email                                | stub repo; spec in isonim-pm                                                                                                                                                  |
| isonim-examples                              | no               |     77,022 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | demo briefs/campaign plan (19K tok), not specs                                                                                                                                |
| isonim-forum                                 | no               |        240 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/isonim-forum                                | stub repo; spec in isonim-pm                                                                                                                                                  |
| isonim-freya                                 | no               |      1,283 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| isonim-gpui                                  | yes              |     13,283 | uncovered (cluster below): isonim-core-framework-and-renderers                                                                                                                                                                                                                                     | yes                      |                                                         |                                                                                                                                                                               |
| isonim-platform                              | yes              |    336,737 | uncovered (cluster below): isonim-platform-threat-models-and-launch                                                                                                                                                                                                                                | yes                      |                                                         |                                                                                                                                                                               |
| isonim-pm                                    | yes              |  4,641,868 | uncovered (cluster below): isonim-core-framework-and-renderers, isonim-editor, isonim-ct-record-and-boundary-recording, isonim-email, isonim-blog-and-libraries, isonim-platform-control-plane, isonim-platform-threat-models-and-launch, isonim-forum-product, isonim-forum-data-and-threat-model | yes                      |                                                         |                                                                                                                                                                               |
| isonim-render-serve                          | no               |      3,084 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| isonim-tui-serve                             | no               |      5,207 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| isonim-tui                                   | yes              |     26,427 | uncovered (cluster below): isonim-core-framework-and-renderers                                                                                                                                                                                                                                     | yes                      |                                                         |                                                                                                                                                                               |
| isonim-web-site                              | no               |     42,057 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/isonim-web-site                             | public user docs (api/concepts/guides ~42K tok), exists only in ~/m/manager                                                                                                   |
| isonim-zgui                                  | no               |         43 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/isonim-zgui                                 | spike, README only                                                                                                                                                            |
| isonim                                       | no               |    179,685 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | product repo: docs are contributors/ audit & scorecard logs (~170K) + vendored refs; design is in isonim-pm                                                                   |
| l4v                                          | no               |     62,956 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir references-gpl/l4v)                                | upstream fork / vendored reference / third-party source                                                                                                                       |
| langserver                                   | no               |     13,406 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir nim-langserver)                                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| libvterm                                     | no               |         89 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir isonim/refs/libvterm)                              | upstream fork / vendored reference / third-party source                                                                                                                       |
| llvm-project                                 | no               |  4,225,011 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/llvm-project)                | upstream fork / vendored reference / third-party source                                                                                                                       |
| localstripe                                  | no               |      2,255 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| marketingskills                              | no               |    436,098 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | third-party skill library (not our design)                                                                                                                                    |
| metacraft-billing                            | no               |        264 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/metacraft-billing                           | stub; spec in metacraft-pm                                                                                                                                                    |
| metacraft-cli                                | no               |      3,717 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/metacraft-cli                               | README is an implementation-status doc (15K tok); governing spec is metacraft-specs/infrastructure/metacraft-cli.md (covered)                                                 |
| metacraft-dev-guidelines                     | yes              |    222,582 | covered: clusters-blocksense-infra                                                                                                                                                                                                                                                                 | yes                      |                                                         |                                                                                                                                                                               |
| metacraft-github-actions                     | no               |      1,850 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 2K tok README only                                                                                                                                                            |
| metacraft-pm                                 | yes              |  1,963,111 | covered: metacraft-specs clustering                                                                                                                                                                                                                                                                | yes                      |                                                         |                                                                                                                                                                               |
| metacraft-web                                | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | repo missing everywhere; spec in metacraft-pm                                                                                                                                 |
| miden-vm                                     | no               |    377,273 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| mold                                         | no               |     15,905 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/mold)                        | upstream fork / vendored reference / third-party source                                                                                                                       |
| mollusk                                      | no               |      8,231 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| ngx-isonim                                   | no               |      2,676 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 3K                                                                                                                                                                            |
| nim-acp                                      | no               |      1,637 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 2K                                                                                                                                                                            |
| nim-agent-harbor                             | no               |        499 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 0.5K                                                                                                                                                                          |
| nim-agents-isonim-viewmodels                 | no               |        693 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 0.7K                                                                                                                                                                          |
| nim-agents                                   | no               |        439 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 0.4K                                                                                                                                                                          |
| nim-chronos                                  | no               |     12,573 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-cli-spec                                 | no               |        117 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/nim-cli-spec                                | stub README (117 tok); the Clispec-Library spec lives in reprobuild-pm/spec/Clispec-Library.md (reprobuild clustering; newest copy in worktree ~/m/clispec-mgr/reprobuild-pm) |
| nim-everywhere                               | no               |      1,879 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-faststreams                              | no               |      5,292 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-libvterm                                 | no               |      7,099 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-pty                                      | no               |      4,171 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-results                                  | no               |        483 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-shm-gset                                 | yes              |     25,404 | uncovered (cluster below): nim-shm-shared-memory-libraries                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| nim-shm-lease                                | yes              |     44,098 | uncovered (cluster below): nim-shm-shared-memory-libraries                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| nim-shm-queue                                | yes              |        312 | uncovered (cluster below): nim-shm-shared-memory-libraries                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| nim-stackable-hooks                          | yes              |     37,885 | uncovered (cluster below): io-mon-and-stackable-hooks                                                                                                                                                                                                                                              | yes                      |                                                         |                                                                                                                                                                               |
| nim-stew                                     | no               |      1,498 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim-termctl                                  | no               |      5,699 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nim                                          | no               |    280,672 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir codetracer-nim)                                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| nimbus-dvt                                   | no               |          0 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nix-blockchain-development                   | no               |      3,296 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 3K                                                                                                                                                                            |
| nix-codetracer-toolchains                    | no               |      1,646 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 2K                                                                                                                                                                            |
| nix-nim-development                          | no               |         20 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | empty                                                                                                                                                                         |
| nix                                          | no               |    285,634 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/nix)                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| nixos-modules                                | yes              |    141,937 | covered: reprobuild-specs / reprobuild / runquota / nixos-modules clustering                                                                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| noir                                         | no               |  3,063,657 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| opentofu                                     | no               |    273,752 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/opentofu)                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| platform                                     | yes              |    496,008 | covered: agent-harbor clustering (scope: specs/, platform/specs; docs/ + ah-lib/ NOT confirmed - see ah-\* clusters here)                                                                                                                                                                          | no                       | ~/ah/dev/platform                                       |                                                                                                                                                                               |
| protocol                                     | no               |    127,242 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir miden-protocol)                                    | upstream fork / vendored reference / third-party source                                                                                                                       |
| radicle                                      | no               |    165,326 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/references/radicle                          | upstream fork / vendored reference / third-party source                                                                                                                       |
| renderdoc                                    | no               |    206,936 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| reprobuild-brew-packages                     | no               |         26 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-brew-packages                    | README only                                                                                                                                                                   |
| reprobuild-cmake                             | no               |    996,591 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| reprobuild-ct-test-runner                    | no               |      1,641 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-ct-test-runner                   | README only                                                                                                                                                                   |
| reprobuild-examples                          | no               |        515 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| reprobuild-llm-agent-packages                | no               |      1,771 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-llm-agent-packages               | README only                                                                                                                                                                   |
| reprobuild-nix-packages                      | no               |        190 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-nix-packages                     | README only                                                                                                                                                                   |
| reprobuild-packages                          | no               |      1,277 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-packages                         | package-recipe corpus; READMEs only                                                                                                                                           |
| reprobuild-pm                                | yes              |  3,284,721 | covered: reprobuild-specs / reprobuild / runquota / nixos-modules clustering                                                                                                                                                                                                                       | yes                      | (dir reprobuild-specs)                                  |                                                                                                                                                                               |
| reprobuild-scoop-packages                    | no               |        185 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | no                       | ~/m/manager/reprobuild-scoop-packages                   | README only                                                                                                                                                                   |
| reprobuild-test-adapters                     | no               |        447 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| reprobuild-web-site                          | yes              |      7,716 | uncovered (cluster below): website-design-system-and-sites                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| reprobuild                                   | yes              |    321,879 | covered: reprobuild-specs / reprobuild / runquota / nixos-modules clustering                                                                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| reproos-web-site                             | yes              |      6,243 | uncovered (cluster below): reproos-product-docs                                                                                                                                                                                                                                                    | no                       | ~/m/reprobuild-website-work/reproos-web-site            |                                                                                                                                                                               |
| reproos                                      | yes              |     22,776 | uncovered (cluster below): reproos-product-docs                                                                                                                                                                                                                                                    | no                       | ~/ah/voice-campaign/reproos                             |                                                                                                                                                                               |
| revm                                         | no               |    154,279 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| runquota                                     | yes              |     95,577 | covered: reprobuild-specs / reprobuild / runquota / nixos-modules clustering                                                                                                                                                                                                                       | yes                      |                                                         |                                                                                                                                                                               |
| sbpf                                         | no               |      7,926 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| sel4                                         | no               |     42,734 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir references-gpl/seL4)                               | upstream fork / vendored reference / third-party source                                                                                                                       |
| spack                                        | no               |    342,676 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/spack)                       | upstream fork / vendored reference / third-party source                                                                                                                       |
| stackable-hooks-macos-tools                  | yes              |      1,788 | uncovered (cluster below): io-mon-and-stackable-hooks                                                                                                                                                                                                                                              | no                       | ~/m/manager/stackable-hooks-macos-tools                 |                                                                                                                                                                               |
| sui                                          | no               |  1,177,503 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| sway                                         | no               |    155,708 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| sync-engine                                  | no               |     14,365 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir isonim/references/stripe-sync-engine)              | upstream fork / vendored reference / third-party source                                                                                                                       |
| term-assert-cmd                              | no               |      1,115 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | README only                                                                                                                                                                   |
| terraform                                    | no               |     64,203 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/terraform)                   | upstream fork / vendored reference / third-party source                                                                                                                       |
| test-certificates-spec                       | yes              |     78,978 | uncovered (cluster below): test-certificates-standard                                                                                                                                                                                                                                              | no                       | ~/m/manager/test-certificates-spec                      |                                                                                                                                                                               |
| test-certificates-tools                      | yes              |     21,915 | uncovered (cluster below): test-certificates-standard                                                                                                                                                                                                                                              | no                       | ~/m/manager/test-certificates-tools                     |                                                                                                                                                                               |
| textual                                      | no               |    284,394 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir isonim/refs/textual)                               | upstream fork / vendored reference / third-party source                                                                                                                       |
| tracing-formats-benchmarks                   | yes              |    171,806 | uncovered (cluster below): codetracer-recorder-satellites                                                                                                                                                                                                                                          | yes                      |                                                         |                                                                                                                                                                               |
| tree-sitter-aiken                            | no               |          7 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| tree-sitter-nim                              | no               |      9,741 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
| turing-db-pm                                 | yes              |      9,093 | covered: turing-db-specs clustering                                                                                                                                                                                                                                                                | yes                      | (dir turing-db-specs)                                   |                                                                                                                                                                               |
| verno                                        | yes              |     14,225 | uncovered (cluster below): codetracer-recorder-satellites                                                                                                                                                                                                                                          | yes                      | (dir b/verno)                                           |                                                                                                                                                                               |
| vivafolio-legacy                             | no               |     28,040 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir vivafolio)                                         | frozen prototype/oracle (28K tok of READMEs), checkout dir is "vivafolio"; not target architecture                                                                            |
| vivafolio-manifests                          | no               |      1,288 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | 2 tiny files (1K tok)                                                                                                                                                         |
| vivafolio-pm                                 | yes              |    278,073 | covered: vivafolio-specs / vivafolio-docs clustering                                                                                                                                                                                                                                               | yes                      | (dir vivafolio-specs)                                   |                                                                                                                                                                               |
| web-site-prototypes                          | yes              |      7,546 | uncovered (cluster below): website-design-system-and-sites                                                                                                                                                                                                                                         | yes                      |                                                         |                                                                                                                                                                               |
| website-design-system                        | yes              |     11,380 | uncovered (cluster below): website-design-system-and-sites                                                                                                                                                                                                                                         | no                       | ~/m/manager/website-design-system                       |                                                                                                                                                                               |
| wild                                         | no               |     35,477 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      | (dir reprobuild/references/wild)                        | upstream fork / vendored reference / third-party source                                                                                                                       |
| zeekstd                                      | no               |      5,760 | uncovered (no review needed)                                                                                                                                                                                                                                                                       | yes                      |                                                         | upstream fork / vendored reference / third-party source                                                                                                                       |
