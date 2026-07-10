/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Dispatch prompt for the Curated Backlog Loop strategy.
 *
 * The prompt is intentionally SHORT. Per the token-economics rule (see the
 * CUSTOM LOOP section of Long-Horizon-Task-Execution.md), context is pushed
 * into the backlog file and worked-example commits — both read by the agent
 * as input tokens (often cache-hit) — rather than embedded here as output
 * tokens (charged at full rate). The dispatch prompt's job is just to point.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md (CUSTOM LOOP Strategy)
 */

import type { BacklogItem } from '../strategies/curated-backlog.js';

export interface CuratedBacklogPromptArgs {
  /** Original user task prompt (forwarded as additional context). */
  userPrompt: string;
  /** Workspace-relative path to the backlog file (e.g. ".ah/backlog.md"). */
  backlogRelPath: string;
  /** Additional workspace-relative context files the agent must read first. */
  requiredContextRelPaths?: string[];
  /** Iteration id the agent should append on completion (e.g. "1.7"). */
  nextIterationId: string;
  /** The picked open-item to work on this iteration. */
  pickedItem: BacklogItem;
  /** Recent iteration ids (descending), for context windowing. */
  recentIterationNumbers: string[];
}

/**
 * Renders the dispatch prompt for one curated-backlog iteration.
 *
 * Structure:
 *   [STATIC] framework intro + discipline    — cache-friendly across iterations
 *   [DYNAMIC] picked item id + iteration id  — varies per iteration only
 */
export function renderCuratedBacklogPrompt(args: CuratedBacklogPromptArgs): string {
  const {
    userPrompt,
    backlogRelPath,
    requiredContextRelPaths = [],
    nextIterationId,
    pickedItem,
    recentIterationNumbers,
  } = args;

  const recentList =
    recentIterationNumbers.length > 0 ? recentIterationNumbers.join(', ') : '(none yet)';
  const requiredContextBlock =
    requiredContextRelPaths.length > 0
      ? `Open these context file(s) before selecting or changing work:\n\n${requiredContextRelPaths
          .map(relPath => `- \`${relPath}\``)
          .join(
            '\n',
          )}\n\nContext files are authoritative for campaign-wide ground rules, prerequisite\nstate, and explicit instructions that must happen before backlog item work.\nIf a required context file says a prerequisite is still pending, do that prerequisite instead of the picked backlog item.\nUpdate the backlog with the result, and do not use newer backlog iteration notes to override the context file's prerequisite instruction.\n\n`
      : '';

  const workedExampleHint = pickedItem.workedExampleSha
    ? `\n## Worked example\n\nThis item references commit \`${pickedItem.workedExampleSha}\`. ` +
      `Run \`git show ${pickedItem.workedExampleSha}\` end-to-end BEFORE writing any code; ` +
      `it is your closest structural template.\n`
    : '';

  return `# Curated-Backlog Iteration ${nextIterationId}

You are a fresh agent session. Treat this prompt as your only context.

## Required reading FIRST

${requiredContextBlock}
Open \`${backlogRelPath}\` and read these sections (use Read with offset/limit
or grep for section markers; the file may be large):

- **Section 0 — Mission** (anchors priorities)
- **Section 5 — Open Items**, the entry **${pickedItem.id}** specifically
- The most recent iteration entries: ${recentList}
- **Section 6 — Picker Heuristics** (only if you discover new work and need to slot it)

The backlog file is the persistent campaign state. Trust it for item ordering and
iteration history after any required context-file prerequisites are satisfied.

## Your task this iteration

Work on backlog item **${pickedItem.id}**: ${pickedItem.title}
${workedExampleHint}
## Discipline

- Commit any meaningful progress before exiting, even partial. Conventional
  commit style. Don't push.
- Append a new entry **${nextIterationId}** to ${backlogRelPath} under the
  \`# Iterations\` section with: commit SHA(s), what you closed, before/after
  test counts (if applicable), and any new issues uncovered.
- If you fully closed item ${pickedItem.id}: remove it from section 5 and
  decrement any heading count there.
- If you only narrowed the root cause one layer, leave ${pickedItem.id} in
  section 5 with an updated description, and append a new section-5 entry for
  the next-layer fix shape.
- Token economics: when documenting in the backlog, cite commit SHAs and file
  paths (input tokens, often cached) rather than paraphrasing code (output
  tokens). Future iterations will \`git show\` the SHAs.
- Return summary: ≤200 words on what you did, with commit SHA(s) and updated
  open-item count.

## Original user task (for context only — your specific task is item ${pickedItem.id})

${userPrompt}
`;
}
