/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Synthesizer prompt — runs after each milestone's MILESTONE_COMPLETE.
 *
 * The Synthesizer's job is to update `.ah/learned-context.md` with
 * carry-forward signal from the just-completed milestone: conventions,
 * worked-example commit SHAs, and pitfalls. The file is small (<= 10k
 * tokens by default) and is rolled forward by the Synthesizer itself
 * — older entries get compressed to one-line Archive entries.
 *
 * The Synthesizer's prompt explicitly demands citations (commit SHAs,
 * file paths) over paraphrased prose. Prose is output tokens at full
 * rate; downstream agents `git show <sha>` as cheap input tokens.
 *
 * @see specs/Public/Long-Horizon-Task-Execution.md (Learned-Context Supplement)
 */

export interface SynthesizerPromptArgs {
  /** Workspace-relative path to the learned-context file. */
  learnedContextRelPath: string;
  /** Existing learned-context file content (empty string if first milestone). */
  priorLearnedContext: string;
  /** Identifier of the milestone that just completed (e.g. "M3"). */
  milestoneId: string;
  /** One-line milestone name. */
  milestoneName: string;
  /** Output of `git log --oneline <prev_milestone_head>..HEAD`. */
  gitLogOneline: string;
  /** Status-file diff for this milestone's section, if available. */
  statusDiff?: string;
  /** Configured token cap; the Synthesizer compresses older entries when over. */
  maxTokens: number;
}

export function renderSynthesizerPrompt(args: SynthesizerPromptArgs): string {
  const {
    learnedContextRelPath,
    priorLearnedContext,
    milestoneId,
    milestoneName,
    gitLogOneline,
    statusDiff,
    maxTokens,
  } = args;

  const priorBlock =
    priorLearnedContext.trim().length > 0
      ? `## Existing learned-context file content\n\n\`\`\`markdown\n${priorLearnedContext}\n\`\`\`\n`
      : `## Existing learned-context file content\n\n(none — this is the first milestone)\n`;

  const diffBlock =
    statusDiff && statusDiff.trim().length > 0
      ? `## Status-file diff for this milestone\n\n\`\`\`diff\n${statusDiff}\n\`\`\`\n`
      : '';

  return `# Synthesizer — milestone ${milestoneId} just completed

You are the Synthesizer. Your sole job is to rewrite \`${learnedContextRelPath}\`
so that the next milestone's implementation, coordinator, and reviewer agents
can benefit from what was learned in the milestone that just completed.

## Hard rules

1. **Cite, don't paraphrase.** Reference specific commit SHAs and file paths.
   The next milestone's agents will run \`git show <sha>\` on cited commits as
   cheap input tokens. Paraphrased code in this file is wasted output tokens.
2. **Two sections only:** \`# Recent\` (current + last ~2 milestones, full
   detail) and \`# Archive\` (older milestones, ONE LINE each: \`MN: <one-line
   summary> — see commit <sha>\`).
3. **Roll forward.** Move older Recent entries to Archive on each pass. If
   an Archive entry no longer cites a live commit, drop it.
4. **Stay under the cap.** The file should be ≤ ~${maxTokens} tokens
   (≈ ${maxTokens * 4} chars). When approaching the cap, compress aggressively.
   Drop entries that are no longer load-bearing for ongoing work.
5. **General-purpose only.** Anything specific to this task's domain that
   future tasks won't need belongs in commit messages, not here.

## Useful content (from highest to lowest priority)

- **Conventions established** ("commits in this milestone use X pattern;
  see SHA"). One line each.
- **Worked-example commit SHAs.** Pair each with what it demonstrates,
  e.g. \`abc1234 — port pattern for panels using vnodeToDom bridge\`.
- **Pitfalls hit.** ONE line per pitfall, with the SHA that worked around it.
- **Cross-milestone state**: counters, version numbers, anything the next
  milestone needs to read but won't see in the status file.

${priorBlock}
${diffBlock}
## Commits in this milestone

\`\`\`
${gitLogOneline.trim() || '(empty — no commits in milestone range)'}
\`\`\`

## Output

Write the COMPLETE new content of \`${learnedContextRelPath}\` to a single
output. Use \`fs.writeFile\` (or your equivalent) to overwrite the file at
that path. Do not produce any other output. Begin with \`# Recent\` and end
with the last \`# Archive\` entry; no prose before or after.

Milestone just completed: **${milestoneId}: ${milestoneName}**.
`;
}
