# Spec-vs-implementation audit: ah-harness (2026-12-10)

Audit task `audit-ah-harness`, group `ah-harness`: Agent-Harnesses,
Agentic-Loop-Case-Studies and ah-lib. This was a read-only audit: no
builds and no test runs. Every filed issue is provisional and needs a
confirmation test.

## SHAs read

| Repository                  | Ref                                   | SHA                                        |
| --------------------------- | ------------------------------------- | ------------------------------------------ |
| agent-harbor/agent-harbor   | `origin/agents` (specs and code)      | `8928ea263080e7e2b0b21c7021dc04bbf9ff1e52` |
| agent-harbor/agent-harbor   | `origin/audit/ah-top-4b-1210` (dedup) | fetched 2026-12-10 08:40 UTC               |
| agent-harbor/agent-harbor   | `origin/audit/ah-top-6a-1210` (dedup) | `da5229dc01`                               |

Every `path:line` reference in this ledger and in the issues is at
`8928ea2630`, unless it says otherwise.

## Method

- The four harness specifications and the two case-study files were read
  by hand against `packages/coding-agent-harness`,
  `packages/delegating-agent-harness`, `packages/workspace-manager-harness`,
  and the engine that runs them (`crates/ah-core/src/task_executor.rs`).
- `specs/ah-lib/` was split across three read-only sub-agents (Opus, high
  effort): inventory §1-8, inventory §9-13, and the overview. Each filed
  finding was re-checked against the tree before filing.
- Duplicates were searched in these places:
  - `issues/` at the tip;
  - `git log -i -S<symbol> -- issues/`;
  - `milestones/`, including `2026-11-25-Spec-Review-Campaign*`, whose
    clusters list only these paths;
  - `docs/audits/`;
  - the two unlanded `origin/audit/*` branches.

  No earlier record of any filed finding exists.

## Per document

### specs/Agent-Harnesses/Agent-Harbor-Harnesses.md

16 statements checked: 10 implemented, 2 DIFFERS, 1 MISSING,
1 UNSPECIFIED, 0 CONTRADICTS, and 2 Status-line corrections.

| Statement (line)                                                                        | Class                                         | Record                                                                                                                                         |
| --------------------------------------------------------------------------------------- | --------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------- |
| Execution model, 4 steps (9-12)                                                         | implemented                                   | `packages/coding-agent-harness/src/agent-loop.ts:130-234`                                                                                      |
| `h` global, coding package (20-21)                                                      | implemented                                   | `code-executor.ts:143`                                                                                                                         |
| `d` global (28)                                                                         | DIFFERS                                       | `issues/2026-12-10-the-delegating-harness-runs-every-snippet-with-the-harness-bound-to-h-while-its-prompt-programs-against-d.org`              |
| `m` global (36)                                                                         | implemented (fixed in f1d1b9a05a)             | `workspace-manager-harness/src/agent-loop.ts:221-224`                                                                                          |
| Manager and loop driver coexist (34)                                                    | implemented                                   | `crates/ah-domain-types/src/task.rs:743-764` (`TaskExecutorEngine::ManagerHarness`)                                                            |
| ACP hybrid mode (42-47)                                                                 | MISSING                                       | `issues/2026-12-10-no-harness-runs-in-acp-hybrid-mode-its-cli-neither-uses-the-acp-llm-adapter-nor-emits-session-update.org`                   |
| File APIs read/write/ls (51-55)                                                         | implemented                                   | `coding-agent-harness/src/harness-impl.ts:357-406`                                                                                             |
| "All file operations enforce path restrictions" (57)                                    | DIFFERS (security)                            | `issues/2026-12-10-the-harness-read-sends-files-a-header-comment-names-outside-the-allowed-roots-to-the-cloud-llm.org`; see also the memory-file issue |
| File APIs optional for delegating and manager (26, 51)                                  | implemented in the classes; the loops cannot enable them (planned) | skipped: `milestones/Agent-Harnesses/Agent-Harnesses.milestones.org` M7 (`:status: planned`)                                                   |
| Three prompt layers; manager adds two sections (63-69)                                  | implemented                                   | the three `system-prompt.ts` files                                                                                                             |
| Loop events common to all three harnesses (75)                                          | implemented                                   | `LoopEvent`, `DelegatingLoopEvent`, `ManagerLoopEvent`                                                                                         |
| ACP server, sub-agent, delegation and orchestration events (76-79)                      | MISSING (emitter never called)                | same issue as ACP hybrid mode                                                                                                                  |
| ContextFiles events "(planned)" (80)                                                    | Status-line correction                        | see below                                                                                                                                      |
| "Future enhancements include AGENTS.md context enrichment ..." (59)                     | Status-line correction                        | see below                                                                                                                                      |
| Server-side fan-out through `parentSessionId` (84)                                      | implemented                                   | `crates/ah-rest-server/src/models.rs:2127-2128` (`parent_registry`), `handlers/tasks.rs:2906`                                                  |
| The delegating harness has a host (implied by 26-30)                                    | UNSPECIFIED                                   | nothing in the tree calls `runDelegatingAgentLoop`; see below                                                                                  |

### specs/Agent-Harnesses/Coding-Agent-Harness.md

22 statements checked: 17 implemented, 3 DIFFERS (one over the cap),
1 MISSING, 0 CONTRADICTS.

- **Implemented:**
  - type definitions and the `Harness` interface (15-90);
  - vm context and builtins (94);
  - the async IIFE and fence stripping (96-104);
  - loop steps 1-3 (110-112);
  - `AgentLoopConfig` defaults: `maxTurns` 50 and snippet timeout 300 000 ms
    (`agent-loop.ts:121`, `code-executor.ts:59`);
  - loop events (133-143);
  - the four prompt sections (147-152);
  - the 10 behavioural rules (158-169, `system-prompt.ts:158-168`);
  - the adapter's methods and defaults (173-182,
    `acp-llm-adapter.ts:47-51, 78-177`);
  - timeouts of 30 s for file ops, 120 s for `run` and 5 min maximum
    (`harness-impl.ts:38-43, 137-140`);
  - controlled globals (200);
  - process cleanup (202, `agent-loop.ts:197`).
- **DIFFERS:**
  - Follow-up content (113, 154):
    `issues/2026-12-10-the-harness-follow-up-prompt-drops-console-output-and-done-status-after-a-failed-or-timed-out-snippet.org`.
  - Path restrictions (198): the security issue above.
  - Not filed (over the cap): "All harness operations support timeouts.
    If `timeoutMs` is omitted, the host applies a safe default" (165).
    `say`, `ask` and the process handle's `write`, `stop`, `kill` and
    `status` ignore `opts`
    (`harness-impl.ts:286-348, 412-418`); only the snippet hard timeout
    bounds `h.ask`.
- **MISSING:** ACP Server Mode (186-194). It is part of the hybrid-mode
  issue.

### specs/Agent-Harnesses/Delegating-Agent-Harness.md

20 statements checked: 14 implemented, 2 DIFFERS, 1 MISSING,
1 UNSPECIFIED, 0 CONTRADICTS, and 1 skipped as planned.

- **Implemented:**
  - types and interface (16-82, `harness-types.ts`);
  - spawn through `createSession` (89);
  - `waitForAgent` defaults of 10 min, maximum 30 min (93,
    `harness-impl.ts:96-98`);
  - `waitForAll` and `waitForAny` (94-95);
  - `getAgentStatus` and `cancelAgent` (99-100);
  - report collection on the parent side (110);
  - the five event kinds (116-120, `harness-impl.ts:444-498`);
  - server-side fan-out (124);
  - the emitter's `sub_agent`/`delegation` methods (126);
  - the four-part prompt and its differences (134-145);
  - behavioural rules (149-159);
  - loop config with three callbacks (163-173);
  - dependence on the coding package (10).
- **DIFFERS:**
  - `d` as the global (8, 152, 177): the `d`-global issue.
  - The handle id "used for all subsequent operations" (89), and waiting
    across turns (93):
    `issues/2026-12-10-the-delegating-harness-forgets-every-sub-agent-when-the-turn-that-spawned-it-ends.org`.
- **MISSING:** report function injection (104-108):
  `issues/2026-12-10-report-functions-a-delegating-harness-defines-never-reach-the-sub-agent-as-h-report.org`.
- **Skipped (planned):** `includeFileApis` cannot be reached through
  `runDelegatingAgentLoop` (130). See Agent-Harnesses M7, `:status: planned`.
- **UNSPECIFIED:** "Each sub-agent runs in its own session with its own
  coding harness instance" (5) depends on a host, and no host exists.

### specs/Agent-Harnesses/Workspace-Manager-Harness.md

18 statements checked: 13 implemented, 2 DIFFERS, 1 MISSING,
0 CONTRADICTS, and 1 skipped as planned.

- **Implemented:**
  - types and interface (16-134);
  - `createSnapshot`'s synthetic id (156, `harness-impl.ts:362-369`);
  - `createBranch` in the library (160, `harness-impl.ts:375-391`);
  - status file default `.ah/status.org`, returning empty content when the
    file is absent, and parent directories (164-167);
    `milestones` is optional and is never parsed;
  - `searchSpecs` falls back to empty results (171);
  - reading memory files (172);
  - strategy docs (196-200, `system-prompt.ts:199-225`);
  - the loop-driver relationship (204-209);
  - the five prompt sections (217-223);
  - behavioural rules (227-240);
  - all callbacks optional, and a missing callback throws (244-275);
  - `executeCode` with `m` (277).
- **DIFFERS:**
  - The REST mapping as shipped (138-150, 160, 233):
    `issues/2026-12-10-the-shipped-manager-harness-host-wires-only-createsession-so-every-other-rest-mapped-method-throws.org`.
    Owner decision.
  - `writeMemoryFile` writes "to `.ah/memory/`" (173):
    `issues/2026-12-10-m-writememoryfile-and-m-writestatusfile-write-outside-ah-memory-and-the-workspace-for-a-name-with-path-segments.org`.
- **MISSING:** the ten orchestration event kinds (179-190). They are part
  of the hybrid-mode issue.
- **Skipped (planned):** optional file APIs through the loop (213).
  Agent-Harnesses M7.

### specs/Agentic-Loop-Case-Studies/README.md and 2026-07-external-review-and-login-campaign.md

The README (line 7) says the case studies are "anecdote and experience,
not specification". Their checkable claims were still checked, 9 in all,
and all 9 hold. There are 0 DIFFERS, 0 MISSING and 0 CONTRADICTS.

- `specs/Agentic-Loop-Design-Insights.md` exists and links back to the
  case studies (line 6).
- The index link resolves.
- The file name follows the `YYYY-MM-<topic>.md` convention.
- `specs/Interactive-Login-Requests.md` exists.
- `ah ask --browser` exists (`crates/ah-cli/src/ask.rs:148`).
- `--incognito` exists, with the `--temporary` alias (`ask.rs:155-168`).
- `ah implement --loop agentic` exists (`crates/ah-cli/src/implement.rs:55`).
- `Spec-Writing.md` § Specification Refinement Methodology exists
  (`specs/Spec-Writing.md:633`).

### specs/ah-lib/ah-lib-overview.md

About 84 statements checked: 47 implemented, 1 DIFFERS, 16 MISSING (all
planned), 6 UNSPECIFIED, 2 CONTRADICTS.

**Implemented:**

- The AHLIB-AREQ1 world-data loader, its contract and refusals (28-33,
  224-257, 261-284): `crates/ah-world-data/src/lib.rs:213-295` and
  `provider_models.rs:206-469`.
- The directory tree (59-136), apart from `extras/`.
- Tier 1 and Tier 2 prompts and the `[prompts]` delivery modes (159-176):
  `crates/ah-prompt-assembly/src/role.rs:160-178`.
- The prompt-as-index (187).
- `--loop=program` and `--ah-lib-overlay` (297, 346).
- Every cross-reference in §9 (364-376).

**CONTRADICTS (filed):** `extras/` (124-125) against inventory:373 and
overview:388:
`issues/2026-12-10-the-ah-lib-overview-tree-places-the-bundled-extensions-under-extras-which-the-tree-and-the-inventory-call-extensions.org`.

**CONTRADICTS (not filed):**

- §7 (342-348) says `--mode=transparent` and the native-driver branch are
  "retired and removed".
  - The code keeps both: `crates/ah-cli/src/implement.rs:158-160, 385-389,
    413-418, 606-607, 821-823`.
  - `specs/CLI/ai-workflow.md:681-688, 731-735` documents both as intended.
  - The removal is AHLIB-M0 in
    `milestones/AH-Lib-Prompt-Delivery.milestones.org:30-61`, which is
    `:status: planned`.
  - Not filed, because the work is planned. It is listed as a Status-line
    correction and an owner question.
- §8 (354-356) says "Per `docs/contributors/Designing-Automated-Tests.md`
  ... Only the LLM server is mocked."
  - The cited document replaces "clocks, network, randomness, third-party
    agents, and external services" (line 10) and documents `mock-agent`
    (62-89).
  - The cited text is a contributor document, not a spec. This goes to the
    owner as a question.

**MISSING, all skipped because a plan lists them as not done:**

- The world-data consumers: tier resolver, launch report line, freshness
  check and the AREQ1 "Observed" condition (34-42, 234-235, 254-257,
  264-291). Plan: `milestones/2026-12-04-Shared-Agent-Configuration.milestones.org:1793-1811`
  (SAC-M14, `in_progress`, deliverables 4 and 5 unchecked).
- The `<system_instructions>` tags and Codex's `--instruction` (176-177).
  Plan: AHLIB-M4.
- `.ah/ah-lib` materialization and the read-only bind-mount (188-196).
  Plan: AHLIB-M5.
- The prompt-as-index evaluation and the `llm-api-proxy` E2E (206, 358).
  Plan: AHLIB-M6.
- The program-mode scaffold, `src/ui`, `setIndicatorState` and
  `/api/v1/ui/stream` (299-336). Plans: AHLIB-M2 and
  `milestones/2026-10-05-UI-Introspection-and-Steering-Broker.milestones.org`
  M3.

### specs/ah-lib/ah-lib-file-inventory.md, §1-8 (lines 1-186)

About 89 statements checked: 57 implemented, 21 DIFFERS, 0 MISSING
(1 planned and skipped), 0 UNSPECIFIED, 0 CONTRADICTS.

**Implemented:**

- The rust-embed library (12): `crates/ah-lib-loader/src/lib.rs:28-31`.
- `--ah-lib` and `--ah-lib-overlay` (14): `crates/ah-cli/src/lib.rs:413-421`.
- Every root file, role prompt, persona, manager situation listed, skill,
  topic page, guide, the 18 lenses, format spec and template the span
  names exists, with the consumer it names, apart from the rows below.

**DIFFERS (filed):**

- The completeness claim (16):
  `issues/2026-12-10-the-ah-lib-file-inventory-calls-itself-the-catalog-of-all-ah-lib-assets-but-omits-about-eighty-shipped-files.org`.
  Owner decision.
- "Links stay inside `ah-lib/`" (98):
  `issues/2026-12-10-the-agentic-development-skill-pages-link-outside-ah-lib-although-the-inventory-says-their-links-stay-inside.org`.
  Owner decision.
- The shared review harness's severities and aggregation (139):
  `issues/2026-12-10-the-shared-review-harness-has-no-severity-ratings-or-verdict-aggregation-and-the-reviewer-role-asks-for-fields-it-lacks.org`.

**DIFFERS (over the cap, not filed):** see "Extra gaps over the caps".

**Skipped (planned):** sandbox remount into `.ah/ah-lib/` (13). Plan:
AHLIB-M5, `milestones/AH-Lib-Prompt-Delivery.milestones.org:225-245`.

### specs/ah-lib/ah-lib-file-inventory.md, §9-13 (lines 187-422)

About 230 statements checked: 95 implemented, 39 DIFFERS (3 of them
planned), 52 MISSING (omitted files), 1 UNSPECIFIED, 0 CONTRADICTS.

**Implemented:**

- All 61 named templates exist.
- Every `renderWorkflowTemplate` call fills exactly its template's
  placeholders (`ah-lib/loops/utils.ts:516-527`, checked across all 31
  call sites).
- The five routers and their CLI commands: `implement.rs:462-464`,
  `research_cmd.rs:690`, `spec.rs:1458`, `plan.rs:829-831`,
  `design_cmd.rs:167`.
- The engine's aggregation, supervisor, iteration cap and closure
  (`milestone-execution.ts:722-770`).
- The five extension bundles named.
- The world-data provider files (414-421).

**MISSING (52):** files the claimed-complete catalog omits. They are folded
into the completeness issue above.

**DIFFERS (over the cap, not filed):** see "Extra gaps over the caps".

**Planned (Status-line corrections):**

- Lines 344-346, the program UI: UI-Introspection M3.
- Line 422, the world-data readers: SAC-M14.

## Status-line corrections (for the owner)

1. `Agent-Harbor-Harnesses.md:59` calls the following "Future
   enhancements": AGENTS.md context enrichment, frontmatter guide
   injection and ContextFiles dedup tracking.
   - All three are implemented:
     - `packages/coding-agent-harness/src/file-apis.ts:51-120` (`enrichedRead`);
     - `agents-md.ts` (`findAgentsMdFiles`, `extractGuideReferences`);
     - `context-tracker.ts`;
     - `acp-server.ts:111-124` (`emitContextFiles`).
   - Agent-Harnesses M3, M4 and M5 are `completed`.
2. `Agent-Harbor-Harnesses.md:80` marks ContextFiles events "(planned)".
   They are implemented, as above, apart from the emitter wiring that the
   hybrid-mode issue covers.
3. `ah-lib-overview.md` §§3 (the assembly tags), 4, 6, 7 and 8 are written
   in the present tense. Their plans are `:status: planned`:
   AHLIB-M0, M2, M4, M5 and M6 in
   `milestones/AH-Lib-Prompt-Delivery.milestones.org`.
4. `ah-lib-overview.md` "Planned Changes: Enabled Practices":
   - Item 1 (380-385) is implemented: EP2 is `completed`
     (`crates/ah-prompt-assembly/src/assembly.rs:115`, `[[prompt_fragments]]`).
   - Item 2 (387-393) is mostly implemented: the built-in extensions ship.
     EP9's promotion schedule is still planned. EP12's "workspace
     Coordinator" is `superseded` by Fleet Manager FM3.
5. `ah-lib-overview.md` "Planned Changes: Graph Templates" (397-400) is
   partly implemented: GW1-GW4 are `done` (`packages/workflow-sdk/src/graph.ts`).
   GW5 and GW6 are still planned.
6. `ah-lib-file-inventory.md:344-346` (program UI build) and `:422`
   (world-data readers) describe planned work as shipped.
7. Plan bookkeeping in `milestones/`. These are for the plan owners; they
   are not spec Status lines.
   - `milestones/Agent-Harnesses/Agent-Harnesses.milestones.org`: M0, M1
     and M2 are `planned`, but the packages are renamed, the specs exist
     and `file-apis.ts` exists.
   - `milestones/Harness-Types.milestones.org:109` ticks "report function
     injection", which is missing (see the report-functions issue).
   - AHLIB-M0 deliverable 1 is unticked, though the overview exists.
   - SAC-M14's verification entries are "pending", though
     `crates/ah-world-data/tests/sac_m14_world_data.rs:182, 371` exist.
   - `milestones/2026-10-22-Workspace-Templates-and-Org-Chart.milestones.org:281-284`
     says that no inventory exists.

## Unspecified behaviour noticed (ledger only)

**Harness packages:**

- Escaping the vm context. The context exposes host constructors, so
  `h.constructor.constructor('return process')()` reaches `process` and
  `require`. `Coding-Agent-Harness.md:94` says `require`, `fs` and
  `child_process` "are unavailable". Line 201 says this is not a sandbox
  against the model.
- `ProcessHandle.wait()` on a process that has already exited returns
  empty `stdout`/`stderr`. Its listeners are attached at the time of the
  call (`harness-impl.ts:291-314`).
- Execution after a timeout. When the snippet's hard timeout fires, the
  snippet's pending promises keep running into the next turn. The race in
  `code-executor.ts` rejects but does not stop the snippet.
- Non-interactive `ask`. With no `onAsk`, as in both CLIs, `h.ask` answers
  by itself: `confirm` returns its default, or `true` when none is given
  (`agent-loop.ts:105-115`).
- `SubAgentResult.durationMs` is measured when the result is read, not
  when the sub-agent finished.
- The ACP adapter reads `params.content` or `params.message` from
  `session/prompt` (`acp-llm-adapter.ts:209-227`).

**ah-lib** (from the sub-agents' reports, spot-checked):

- `provider_catalog_asset` silently skips a provider file whose name does
  not start with a letter or digit.
- An unknown `system-prompt-mode` falls back to `auto`.
- `ah-lib/README.md` says "12 reviewers" and `review-agents/fragments/`;
  there are 18 lenses and no fragments directory.
- No consumer reads the lenses' `blocking:` front matter.
- The design target slug is not checked for `..` (`design-targets.ts:75-82`).
- The templates disagree on the closure command: `ah review milestone`
  against `ah milestone complete`.

## Questions for the owner

1. The manager harness host. Must the CLI host wire the REST table (138-150)?
   Or may the product run the manager degraded, without session monitoring?
   If degraded is allowed, should the prompt stop teaching the methods
   that the host leaves unwired?
2. The inventory's completeness. Is it the catalog of every ah-lib asset,
   kept so by a check, or only of the assets it describes?
3. Repository links in skills. May ah-lib skill pages link to the
   repository's `specs/`, or must they be self-contained?
4. Overview §7. Will AHLIB-M0 remove `--mode=transparent` and the native
   path? If so, `specs/CLI/ai-workflow.md` must change. If not, §7 must.
5. Overview §8 against `docs/contributors/Designing-Automated-Tests.md`:
   which text is the testing policy for ah-lib, "only the LLM server is
   mocked" or the deterministic-doubles rule?
6. Inventory §12 (383) says "without mocking filesystem or process
   boundaries", yet 19 of 32 test files `vi.mock` the SDK. Is the sentence
   the target, or the tests?
7. `Coding-Agent-Harness.md:201` says the restrictions are "not a security
   sandbox" against the model. Is a path chosen by repository content (the
   `@dev-guide` issue) meant to be covered by the path restrictions?
8. `workflows/feature-elaboration.md`, `coherence-refinement.md` and
   `fragments/write-output.md` have no consumer. Should they be wired up
   or deleted?

## Extra gaps over the caps (not filed)

These are verified DIFFERS that would have exceeded the 12-issue cap. Each
cites inventory or overview lines at `8928ea2630`.

1. **Timeouts on `say`, `ask` and process-handle operations.**
   `Coding-Agent-Harness.md:165` against `harness-impl.ts:286-348, 412-418`.
   Severity low.
2. **Manager-situation rows (inventory 68-70).**
   - Channel-Message is an inbound message handler, not a broadcast
     (`agents/manager/Channel-Message.md:11-14`).
   - Feedback-Recommendation recommends an answer
     (`Feedback-Recommendation.md:9-11`).
   - Heartbeat-Decision has no token, reviewer-rotation or consolidation
     actions (`Heartbeat-Decision.md:13-37`).
3. **`--prompt-mode=full|lite` (inventory 38-39).** No such flag exists.
   The tier comes from `prompts.system-prompt-mode`
   (`crates/ah-prompt-assembly/src/role.rs:276-281`).
4. **"`ah agent question`" (inventory 67).** No such subcommand exists in
   `crates/ah-cli/src/lib.rs:853-1100`.
5. **Skill rows.**
   - Blind-Persona-Testing (87) is about buyer-persona reactions, not UX
     verification.
   - Website-Prototyping (94) forbids Tailwind
     (`skills/Website-Prototyping.md:43`).
6. **Lens rows.**
   - Security-Lifecycle (162) reviews concurrency and stale capabilities,
     not secret wiping.
   - Compatibility-Policy (148) argues against compatibility shims.
7. **Guide, role and template rows.**
   - Testing-Architecture (128) has no anti-vacuity or mutation text.
   - The implementation role (44) uses `allowed_mocks`, not header
     comments.
   - Rollout-Roadmap (182) has no alpha, beta, GA or rollback gates.
8. **Milestone-execution rows.**
   - `coordination.md` (198) does no merging or squashing.
   - `review.md` (196) is a codebase review "with no diff".
   - The implementer is not "in isolated branch" (195, 313); see
     `milestone-execution.ts:687-701`.
   - Reviewers do not run "concurrently" by default (314); see
     `review-isolation.ts:183-219`.
9. **Inventory §12 (383).** It says "without mocking filesystem or process
   boundaries", but `implement-loop.test.ts:43-62` mocks `runAh`.
10. **Test-row coverage claims (391, 395, 396, 401, 404, 407).** The named
    tests do not cover what the rows say. For example, no test exercises
    lens rotation, and the front-matter test uses one fixture.
11. **Unused Tier-2 templates (189).** `feature-elaboration.md`,
    `coherence-refinement.md` and `fragments/write-output.md` have no
    consumer.
12. **Utility and template rows.** `authoritative.ts` (354), `gate.ts` (356),
    `spawn-parentage.ts` (359), iterative-planning (206, 209, 210),
    lifecycle labels (267, 274, 275, 277), (200) and (289) do not match
    their files.

## Out-of-scope candidates

| Candidate                                                                                                                                                                                       | Owning group             |
| ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ |
| `AcpLlmAdapter` reads `params.content`/`message`. ACP's `session/prompt` carries `params.prompt` (`acp-llm-adapter.ts:209-227`).                                                                 | ah-top (`specs/ACP.md`)  |
| `ah agent question` in `specs/CLI/agent-ui.md:255` has no `AgentCommands::Question`                                                                                                              | ah-cli                   |
| The live `ah plan` path reads `--iterations` only in `--dry-run`, and `--review` is not standalone (`ah-lib/loops/rigid/plan.ts:345-413`)                                                        | ah-top (`specs/Iterative-Planning.md`) |
| SAC-M14 verification entries are stale "pending"; world-data has no consumer                                                                                                                    | ah-sac                   |
| Built-in extension manifests mix `extra.toml` and `extension.toml`                                                                                                                              | ah-top (`specs/Extensions.md`) |
| Nothing dispatches the issue-hunting templates                                                                                                                                                  | ah-fb                    |
| `specs/Configuration.md` § the launch prompt of an `assembly` launch is pending approval                                                                                                        | ah-top                   |

## Not read

- Inventory §5-§9 and §12: guide, skill, lens and template bodies were
  checked by their headers, descriptions and targeted greps, not read end
  to end. The "repeats none of them" claim (98) was not judged.
- Overview 162-163: vendor KV-cache and instruction-hierarchy claims
  cannot be checked from code.
- Overview 203: the Extensions mechanism details belong to
  `specs/Extensions.md`, which is out of scope.

Every document in scope was read in full. The rows above are the only
partial checks.
