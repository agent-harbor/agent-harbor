/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The pure rules `ah plan` is specified by: iteration modes, milestone-file
 * structural validation, and the parallel-track master file. See
 * `specs/Public/Iterative-Planning.md` and `Iterative-Planning-Decisions.md`.
 */

/** Parsed form of `--iterations`. */
export type IterationMode =
  | { kind: 'single' }
  | { kind: 'auto' }
  | { kind: 'fixed'; count: number };

/**
 * Parse `--iterations`.
 *
 * `1` is the single-pass surface, `auto` (and an absent flag, per decision D5)
 * lets the agent review and refine until it judges the file clean, and `N >= 2`
 * runs exactly N review-and-fix cycles plus a final review-only pass. `0` is
 * rejected rather than silently treated as "no iterations".
 */
export function parseIterationMode(raw: string | undefined): IterationMode {
  if (raw === undefined) return { kind: 'auto' };

  const trimmed = raw.trim();
  if (trimmed.toLowerCase() === 'auto') return { kind: 'auto' };

  if (!/^\d+$/.test(trimmed)) {
    throw new Error(
      `invalid value for --iterations: '${trimmed}': expected '1', 'auto', or a positive integer`,
    );
  }
  const n = Number.parseInt(trimmed, 10);
  if (n === 0) throw new Error("iteration count must be >= 1 or 'auto'");
  return n === 1 ? { kind: 'single' } : { kind: 'fixed', count: n };
}

/** Render an iteration mode the way the dry-run summary reports it. */
export function formatIterationMode(mode: IterationMode): string {
  switch (mode.kind) {
    case 'single':
      return 'Single';
    case 'auto':
      return 'Auto';
    case 'fixed':
      return `Fixed(${mode.count})`;
  }
}

/**
 * Strip a markdown code fence a model may have wrapped org output in.
 *
 * Models asked for an org file routinely return it fenced. Writing the fence
 * into a `.milestones.org` breaks every downstream parser, and the fence is
 * unambiguous, so it comes off.
 */
export function stripCodeFences(content: string): string {
  let out = content;
  for (const prefix of ['```org\n', '```\n']) {
    if (out.startsWith(prefix)) {
      out = out.slice(prefix.length);
      break;
    }
  }
  for (const suffix of ['\n```', '\n```\n']) {
    if (out.endsWith(suffix)) {
      out = out.slice(0, out.length - suffix.length);
      break;
    }
  }
  return out;
}

/** Structural sections a generated milestone file must contain. */
const REQUIRED_SECTIONS: Array<{ probe: string; issue: string }> = [
  { probe: '#+TITLE:', issue: 'Missing #+TITLE header' },
  { probe: '* Document', issue: 'Missing * Document section' },
  { probe: '* Milestones', issue: 'Missing * Milestones section' },
  { probe: '** M0:', issue: 'Missing ** M0: milestone entry' },
  { probe: '*** Deliverables', issue: 'Missing *** Deliverables subsection' },
  { probe: '*** Verification', issue: 'Missing *** Verification subsection' },
];

/**
 * Structural problems in generated milestone output.
 *
 * This reports rather than rejects: a partial plan a human can repair beats
 * discarding a long generation run, and `ah lint` gives the detailed
 * diagnostics. The caller writes the file either way.
 */
export function validateMilestonesOutput(content: string): string[] {
  const body = stripCodeFences(content);
  return REQUIRED_SECTIONS.filter(section => !body.includes(section.probe)).map(
    section => section.issue,
  );
}

/** Capitalize the first character of a track name. */
export function capitalizeFirst(value: string): string {
  return value.length === 0 ? value : value[0].toUpperCase() + value.slice(1);
}

/** The coordination file that ties parallel track plans together. */
export function generateMasterFile(
  tracks: Array<{ track: string; filename: string }>,
  today: string,
): string {
  const header = [
    '#+TITLE: Master Milestone Plan',
    '',
    '* Document',
    '  :PROPERTIES:',
    '  :next_steps: Begin M0 in all tracks',
    `  :last_updated: ${today}`,
    '  :current_milestone: M0',
    `  :executive_summary: Parallel track plan generated — ${tracks.length} tracks`,
    '  :END:',
    '',
    '* Tracks',
    '',
  ].join('\n');

  const body = tracks
    .map(
      ({ track, filename }) =>
        `** ${capitalizeFirst(track)} Track\n   See [[file:${filename}][${filename}]]\n`,
    )
    .join('\n');

  return `${header}${body}`;
}

/**
 * The hint shown when `ah plan` is invoked without a goal. The copy mirrors
 * the "Editor template" section of `specs/Public/Iterative-Planning.md`.
 */
export const PLAN_EDITOR_HINT = `# Please describe what you want to plan above. Be specific about
# WHAT is being built, not HOW. The planning agent decomposes the
# "how" into milestones.
#
# Example: "Add per-tenant Postgres sharding to the billing service,
# including a directory shard for the tenant registry and the
# observability hooks for the BA-M9 promotion-gate metrics."
#
# An empty prompt aborts.
# Comment lines like this are stripped before processing.
#
# Output goes to:   {{INFERRED_OUTPUT_PATH}}
# Iterations:       {{ITERATIONS}}`;

/** Fill the editor hint's placeholders for the current flag values. */
export function formatPlanEditorHint(
  output: string | undefined,
  iterationsRaw: string | undefined,
): string {
  return PLAN_EDITOR_HINT.replace(
    '{{INFERRED_OUTPUT_PATH}}',
    output ?? '<inferred from goal>',
  ).replace('{{ITERATIONS}}', iterationsRaw ?? 'auto');
}

/**
 * Strip the hint block from what the editor saved.
 *
 * The hint is removed verbatim — with its leading newline first, then without
 * — rather than by dropping every `#` line, because a goal may legitimately
 * contain one.
 */
export function processPlanTemplate(content: string, hint: string): string {
  return content.replace(`\n${hint}`, '').replace(hint, '').replace(/\r\n/g, '\n');
}
