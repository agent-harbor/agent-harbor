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
  { probe: '* Introduction', issue: 'Missing * Introduction section' },
  { probe: '* Milestones', issue: 'Missing * Milestones section' },
  { probe: '** M0:', issue: 'Missing ** M0: milestone entry' },
  { probe: '*** Deliverables', issue: 'Missing *** Deliverables subsection' },
  { probe: '*** Verification', issue: 'Missing *** Verification subsection' },
];

/**
 * Drawer properties the `ah lint` gate behind `ah milestone check` requires.
 *
 * These are not a second opinion about the format — they are exactly
 * `crates/ah-cli/src/lint/rules.rs`'s `check_document_properties` and
 * `check_introduction_properties`, restated here so the generator learns about
 * a violation at generation time rather than from the gate that refuses the
 * file afterwards. `ah milestone check` remains the authority; this is the
 * early warning.
 */
const REQUIRED_DRAWER_PROPERTIES: Array<{ section: string; property: string }> = [
  { section: 'Document', property: 'next_steps' },
  { section: 'Document', property: 'last_updated' },
  { section: 'Document', property: 'current_milestone' },
  { section: 'Introduction', property: 'initiative_goals' },
  { section: 'Introduction', property: 'related_specs' },
];

/**
 * Top-level sections `ah lint` refuses outright (`check_no_prohibited_sections`).
 *
 * A planner asked for an org document reaches for these headings constantly —
 * "Overview", "Timeline", "Dependencies" are how a human would write a plan —
 * and each one is a hard lint error, so a plan that reads perfectly well to a
 * person is refused by the toolchain that has to run it.
 */
const PROHIBITED_SECTIONS = ['Overview', 'Approach', 'Timeline', 'Dependencies', 'Future Work'];

/** Milestone `:status:` values `ah lint` accepts. */
const MILESTONE_STATUSES = [
  'planned',
  'in_progress',
  'partially_completed',
  'completed',
  'blocked',
  // Terminal: the milestone's product path was retired and will never be
  // implemented. See `ah-lib/specs/Milestones-Files.md` §"Terminal statuses".
  'superseded',
  'done',
];

/**
 * Structural problems in generated milestone output.
 *
 * This reports rather than rejects, and the caller writes the file either way:
 * a partial plan a human can repair beats discarding a long generation run.
 * What CHANGED is the rule set. It used to probe for six substrings, which is
 * why `ah plan` could report a clean generation and then hand `ah milestone
 * check` a file the gate refuses — every plan the pipeline produced was missing
 * `* Introduction` and `:last_updated:`, and nothing between the generator and
 * the gate said so. The checks below are the gate's own requirements, so the
 * two agree about what a milestone file is.
 */
export function validateMilestonesOutput(content: string): string[] {
  const body = stripCodeFences(content);
  const issues: string[] = REQUIRED_SECTIONS.filter(section => !body.includes(section.probe)).map(
    section => section.issue,
  );

  for (const { section, property } of REQUIRED_DRAWER_PROPERTIES) {
    if (!body.includes(`* ${section}`)) continue; // already reported above
    if (!sectionDrawerHas(body, section, property)) {
      issues.push(`* ${section} section missing required property :${property}:`);
    }
  }

  const lastUpdated = sectionDrawerValue(body, 'Document', 'last_updated');
  if (lastUpdated !== undefined && !/^\d{4}-\d{2}-\d{2}$/.test(lastUpdated)) {
    issues.push(`Invalid :last_updated: '${lastUpdated}', expected YYYY-MM-DD`);
  }

  for (const heading of topLevelHeadings(body)) {
    for (const prohibited of PROHIBITED_SECTIONS) {
      if (heading.startsWith(prohibited)) {
        issues.push(`Prohibited section * ${heading} (ah lint rejects it)`);
      }
    }
  }

  for (const { title, status } of milestoneStatuses(body)) {
    if (status === undefined) {
      issues.push(`Milestone '${title}' missing :status: property`);
    } else if (!MILESTONE_STATUSES.includes(status)) {
      issues.push(
        `Milestone '${title}' has invalid :status: '${status}' ` +
          `(one of: ${MILESTONE_STATUSES.join(', ')})`,
      );
    }
  }

  return issues;
}

/** Top-level (`* `) headings, excluding org keyword lines. */
function topLevelHeadings(body: string): string[] {
  return body
    .split(/\r?\n/)
    .filter(line => /^\*\s+\S/.test(line))
    .map(line => line.replace(/^\*\s+/, '').trim());
}

/** The lines of a top-level section's PROPERTIES drawer. */
function sectionDrawer(body: string, section: string): string[] {
  const lines = body.split(/\r?\n/);
  const start = lines.findIndex(line => line.trim() === `* ${section}`);
  if (start < 0) return [];
  const drawer: string[] = [];
  let inDrawer = false;
  for (const line of lines.slice(start + 1)) {
    if (/^\*\s+\S/.test(line)) break;
    const trimmed = line.trim();
    if (trimmed === ':PROPERTIES:') {
      inDrawer = true;
      continue;
    }
    if (trimmed === ':END:') break;
    if (inDrawer) drawer.push(trimmed);
  }
  return drawer;
}

function sectionDrawerHas(body: string, section: string, property: string): boolean {
  return sectionDrawer(body, section).some(line => line.startsWith(`:${property}:`));
}

function sectionDrawerValue(body: string, section: string, property: string): string | undefined {
  const line = sectionDrawer(body, section).find(entry => entry.startsWith(`:${property}:`));
  return line === undefined ? undefined : line.slice(property.length + 2).trim();
}

/** Each `** <id>: <title>` milestone and the `:status:` in its drawer. */
function milestoneStatuses(body: string): Array<{ title: string; status: string | undefined }> {
  const lines = body.split(/\r?\n/);
  const found: Array<{ title: string; status: string | undefined }> = [];
  for (let i = 0; i < lines.length; i++) {
    if (!/^\*\*\s+\S/.test(lines[i])) continue;
    const title = lines[i].replace(/^\*\*\s+/, '').trim();
    let status: string | undefined;
    let inDrawer = false;
    for (const line of lines.slice(i + 1)) {
      if (/^\*{1,3}\s+\S/.test(line)) break;
      const trimmed = line.trim();
      if (trimmed === ':PROPERTIES:') {
        inDrawer = true;
        continue;
      }
      if (trimmed === ':END:') break;
      if (inDrawer && trimmed.startsWith(':status:')) status = trimmed.slice(8).trim();
    }
    found.push({ title, status });
  }
  return found;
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
