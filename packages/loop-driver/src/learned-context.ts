/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Cross-milestone memory: `.ah/learned-context.md`.
 *
 * After each milestone is marked MILESTONE_COMPLETE, the planning strategy
 * runs a brief Synthesizer agent that updates this file with conventions,
 * worked-example commit SHAs, and pitfalls discovered during the milestone.
 * Subsequent milestones' prompts inject this file's content as a static-but-
 * milestone-scoped section between the framework's cached base prompt and
 * the milestone-specific dynamic content.
 *
 * The file has two sections:
 *   # Recent  — current and last 1–2 milestones, full detail
 *   # Archive — older milestones compressed to one line each (id + sha + summary)
 *
 * The Synthesizer is responsible for rolling entries from Recent to Archive
 * and pruning Archive when the file approaches its token cap.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md (Learned-Context Supplement)
 */

import * as fs from 'node:fs/promises';
import * as path from 'node:path';

/** Default location relative to the workspace root. */
export const LEARNED_CONTEXT_RELATIVE_PATH = '.ah/learned-context.md';

/** Default token cap before the Synthesizer is asked to compress. */
export const LEARNED_CONTEXT_DEFAULT_MAX_TOKENS = 10_000;

/** Rough char-to-token ratio for cap heuristics (4 chars/token, English text). */
const CHARS_PER_TOKEN = 4;

/**
 * Reads `.ah/learned-context.md` if it exists. Returns an empty string when
 * the file does not exist (no carry-forward yet — the first milestone runs
 * without injected context).
 */
export async function readLearnedContext(workspace: string): Promise<string> {
  const filePath = path.join(workspace, LEARNED_CONTEXT_RELATIVE_PATH);
  try {
    return await fs.readFile(filePath, 'utf8');
  } catch (err) {
    if ((err as NodeJS.ErrnoException).code === 'ENOENT') return '';
    throw err;
  }
}

/**
 * Writes the Synthesizer's output to `.ah/learned-context.md`, creating
 * `.ah/` if it does not yet exist.
 */
export async function writeLearnedContext(workspace: string, content: string): Promise<void> {
  const filePath = path.join(workspace, LEARNED_CONTEXT_RELATIVE_PATH);
  await fs.mkdir(path.dirname(filePath), { recursive: true });
  await fs.writeFile(filePath, content, 'utf8');
}

/**
 * Coarse token-count estimate for the cap-management heuristic. Production
 * could use a tokenizer; for routing decisions the char-based estimate is
 * sufficient (we only want to know whether the Synthesizer should compress).
 */
export function estimateTokenCount(content: string): number {
  return Math.ceil(content.length / CHARS_PER_TOKEN);
}

/**
 * Returns true when the Synthesizer should be told to compress older entries
 * because the file is at or above its configured cap.
 */
export function isOverCap(content: string, maxTokens: number): boolean {
  return estimateTokenCount(content) >= maxTokens;
}

/**
 * Builds the prompt section that injects learned-context into a downstream
 * agent prompt. Returns an empty string when the file is empty or unset, so
 * callers can splice unconditionally without worrying about extra blank lines.
 *
 * The section is intentionally framed as STATIC for the duration of one
 * milestone — cache invalidation should happen only at the milestone boundary,
 * when the Synthesizer rewrites the file.
 */
export function renderLearnedContextSection(content: string): string {
  const trimmed = content.trim();
  if (trimmed.length === 0) return '';

  return `# ===============================================================================
# LEARNED CONTEXT (carry-forward across milestones)
#
# Read for conventions established in earlier milestones, worked-example
# commit SHAs (run \`git show <sha>\` on those before writing similar code),
# and pitfalls already encountered. Citations over paraphrase: when a SHA is
# named, prefer reading the commit over re-deriving the pattern.
# ===============================================================================

${trimmed}
`;
}
