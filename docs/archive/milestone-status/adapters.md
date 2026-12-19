# Chat adapter design and verification inventory

At `61cf092f1fb2f8707d74365fd637caacc07fc1dc` all eight originals were under
`electron-app/src/main/browser-automation/adapters/docs/`. Each linked design keeps
its source line order, including the original dependencies, tests, acceptance
checklists and feature-specific metadata examples. The seven provider records
contain 85 numbered and 53 export IDs. Read each suffix below with the stated
provider prefix. [Cloud Sessions](../../../milestones/2026-11-19-Cloud-Sessions.milestones.org)
LEGACY-M10 owns the unresolved cases, including all live verification. Neither
the checklists nor the January [Cloud Automation](Cloud-Automation.md) summary
establish present service behavior. No signed-in checks were run for this audit.

## ChatServiceAdapter

`ChatServiceAdapter.status.md` → [interface design](../../../electron-app/src/main/browser-automation/adapters/docs/ChatServiceAdapter.design.md#core-interfaces).
No milestone IDs. Retain the eight interface sections, CLI, DOM observation
and testing strategy as design context. Compare [base class](../../../electron-app/src/main/browser-automation/adapters/base-adapter.ts),
[exports](../../../electron-app/src/main/browser-automation/adapters/index.ts),
[selector tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/selector.test.ts)
and [type tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/types.test.ts).
The CLI sketch yields to the [ask contract](../../../specs/CLI/ai-workflow.md)
and [Ask Expert integration plan](../../../milestones/Ask-Expert-CLI-Integration.plan.org).
Shared acceptance is folded into the provider checks below.

## Two different integration paths

- **Interactive chat.** [Automation RPC](../../../electron-app/src/main/automation-rpc.ts)
  calls `createAdapter` for listing and submission. Its switch at lines 5471–5493
  constructs ChatGPT, Claude, Gemini and Grok only. Their 0–5 groups cover
  login, list/load, new chat, prompt and stream. Compare each linked adapter's
  `verifyLogin`, `listChats`, `loadChat`, `newChat` and `submitPrompt` with its
  test source. [UI drift fixtures](../../../electron-app/src/main/browser-automation/adapters/__tests__/ui-drift-2026-12.test.ts)
  and [research fixtures](../../../electron-app/src/main/browser-automation/adapters/__tests__/deep-research-2026-12.test.ts)
  preserve selected December cases. A fixture or a live test definition does
  not establish a current result.
- **Maildir.** [Discovery](../../../scripts/chat-sync.ts) lines 100–109,
  [worker](../../../scripts/download-worker.ts) lines 240–285 and
  [thread extraction](../../../scripts/thread-extractor.ts) lines 114–121
  register all seven extractors. Compare each linked extractor's `listChats`
  and `loadAndExtractMessages` with the numbered export cases. Lines 245–270
  of thread extraction default to ChatGPT message selectors for DeepSeek,
  Kimi and ChatZAI and skip non-assistant turns in that enrichment loop.
  Check attachment and metadata coverage on actual output before closing.
  [Sync integration test](../../../scripts/test-chat-sync-integration.ts) lines
  42–57 name only four providers and depend on supplied URLs.

## Shared export acceptance

Merge the repeated `M-<provider>-Export-` requirements into LEGACY-M10 once,
with provider-specific extensions and exclusions below. All applicable cases
remain pending. [Cloud Automation](Cloud-Automation.md) phases 4–8 preserve
the original shared test records. The following are inspection points.

- **Incr, Files.** Compare [Maildir](../../../scripts/chat-maildir.ts) and each
  extractor's `extractAttachments` with [incremental sync](../../../scripts/test-incremental-sync.ts)
  and [file tests](../../../scripts/test-file-attachments.ts). Verify changed
  and new threads, attachment bytes, metadata and references after resume.
- **Canvas or Artifacts, Thoughts, Branches.** Compare `extractCanvas`,
  `extractMetadata` and `detectEdits` in each extractor with
  [canvas storage](../../../scripts/canvas-extractor.ts),
  [research storage](../../../scripts/research-extractor.ts),
  [threading](../../../scripts/threading-exporter.ts) and its
  [tests](../../../scripts/test-message-threading.ts). Verify version links,
  visible reasoning, citations, tool metadata and the reconstructed edit tree.
  Helpers alone leave end-to-end persistence unresolved.
- **Provider metadata.** For Apps, MCP, Extensions, Projects, Research, Search,
  Modes and LongContext compare the provider's export sections with its
  extractor and [output schema](../../../scripts/chat-export-interfaces.ts).
  No complete round trip for these extensions was established. Deferred and
  investigative cases below retain the original applicability conditions.

## ChatGPT

`ChatGPT.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/ChatGPT.design.md#implementation-milestones).
`M-ChatGPT-` 0–5 and 6–9 (model, search, agent tools, research) remain open
against [adapter](../../../electron-app/src/main/browser-automation/adapters/chatgpt/index.ts)
and [tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/chatgpt-adapter.test.ts).
The December 2–3 notes at lines 18–92 distinguish a normal-chat report from
temporary-chat unavailability. Check tool, plan and citation events separately.
For 10, `exportChat` at line 2617 checks availability only. The test at line
3710 explicitly avoids the optional trigger. Export-Incr, Files, Canvas,
Thoughts, Branches, Apps and Projects remain subject to the shared checks
against the [ChatGPT extractor](../../../scripts/extractors/chatgpt-adapter.ts),
including app attribution and project membership.

## Claude

`Claude.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/Claude.design.md#implementation-milestones).
`M-Claude-` 0–5 and 6–10 (model, thinking, artifact detection/streaming and
projects) remain open against [adapter](../../../electron-app/src/main/browser-automation/adapters/claude/index.ts)
and [tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/claude-adapter.test.ts).
The December 2 probe at lines 18–56 hit a usage limit. Check Effort via `selectEffort` against the [web controls](../../../crates/cloud-providers/docs/Claude-Adapter.md). For 11, `exportChat`
checks privacy settings for the control. For 12, `mcpStatus` at line 1417
unconditionally returns an empty list. [Expected failures](../../../electron-app/src/main/browser-automation/adapters/__tests__/claude-service-reports-only-what-it-did.test.ts)
also cover missing artifacts, projects and connectors. Export-Incr, Files,
Artifacts, Thoughts, Branches, MCP and Projects remain open against the
[Claude extractor](../../../scripts/extractors/claude-adapter.ts), including
artifact versions, connector use and project metadata.

## Gemini

`Gemini.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/Gemini.design.md#implementation-milestones).
`M-Gemini-` 0–5 and 6–7 (quality and research) remain open against
[adapter](../../../electron-app/src/main/browser-automation/adapters/gemini/index.ts)
and [tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/gemini-adapter.test.ts).
Lines 47–87 record the picker stall and a December 3 manual report, with no
finished report in the four CLI attempts. For 8–9, [expected failures](../../../electron-app/src/main/browser-automation/adapters/__tests__/gemini-service-reports-only-what-it-did.test.ts)
cover missing Gems and services. `connectWorkspace` at line 2729 skips missing
toggles and does not confirm the requested state. Export-Incr, Files, Canvas,
Thoughts, Branches and Extensions remain open against the
[Gemini extractor](../../../scripts/extractors/gemini-adapter.ts). Defer
Export-Projects until general availability is established (lines 918–929).

## Grok

`Grok.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/Grok.design.md#implementation-milestones).
`M-Grok-` 0–5 and 6–10 (model, Think, DeepSearch, Imagine and real-time X)
remain open against [adapter](../../../electron-app/src/main/browser-automation/adapters/grok/index.ts)
and [tests](../../../electron-app/src/main/browser-automation/adapters/__tests__/grok-adapter.test.ts).
Lines 18–46 record December 2 replies without a research run. A reported
model substitution in `startDeepResearch` at line 1443 leaves native search
unverified. Export-Incr, Files, Thoughts, Branches and Projects remain open
against the [Grok extractor](../../../scripts/extractors/grok-adapter.ts).
Retain the workspace tier condition and historical Canvas exclusion (line 832).

## DeepSeek

`DeepSeek.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/DeepSeek.design.md#prerequisites).
`M-DeepSeek-` 0–6 (core and model), 7–10 (DeepThink, search, files and
editing) lack interactive RPC registration. [Live probes](../../../electron-app/src/main/browser-automation/adapters/__tests__/live-deepseek.test.ts)
leave login persistence, DOM and branching unverified. For 11 and Export-Incr,
Files, Thoughts, Search and Branches see the [extractor](../../../scripts/extractors/deepseek-adapter.ts)
selector TODO at line 29. Investigate edit support before branch export.
Retain Canvas and Projects exclusions pending native support (lines 377–385,
472–478).

## Kimi

`Kimi.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/Kimi.design.md#prerequisites).
`M-Kimi-` 0–6 (core, language and context), 7–12 (K2, Researcher, URL search,
documents, special modes and edits) lack interactive RPC registration.
[Live probes](../../../electron-app/src/main/browser-automation/adapters/__tests__/live-kimi.test.ts)
leave the bilingual and long-context cases open. For 13 and Export-Incr,
Files, Canvas, Thoughts, Research, Search, Branches, Modes and LongContext see
the [extractor](../../../scripts/extractors/kimi-adapter.ts) selector TODO at
line 29. Investigate artifact output, research stages and edit support first.
Defer Projects pending native support (lines 667–673).

## ChatZAI

`ChatZAI.status.md` → [design](../../../electron-app/src/main/browser-automation/adapters/docs/ChatZAI.design.md#prerequisites).
`M-ChatZAI-` 0–6 (core and model), 7–12 (Deep Think, research, Single/Advanced
search, uploads, special modes and edits) lack interactive RPC registration.
[Live probes](../../../electron-app/src/main/browser-automation/adapters/__tests__/live-chatzai.test.ts)
leave capabilities and DOM assumptions unverified. For 13 and Export-Incr,
Files, Canvas, Thoughts, Research, Search, Branches and Modes see the
[extractor](../../../scripts/extractors/chatzai-adapter.ts) selector TODO at
line 28. Investigate Slides output, research stages and edit support first.
Defer Projects pending native support (lines 609–615).
