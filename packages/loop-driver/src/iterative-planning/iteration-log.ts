/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Iteration-log + "Known issues" persistence for the iterative-planning
 * execution mode (IP-M10).
 *
 * The orchestrator emits one phase completion per call to
 * {@link appendIterationLogEntry}. The log lives at
 * `<output>.iteration-log.md` alongside the milestone file. Each phase
 * (Discovery / Draft / Review N / Fix N / Final Review / Report) produces
 * exactly one entry. A 3-iteration session therefore writes
 * `1 + 1 + 2 * 3 + 1 + 1 = 10` entries, matching the phase list in
 * {@link file:./../../../../../ah-lib/guides/Iterative-Planning-Pattern.md}.
 *
 * Atomicity: every append is implemented as
 *
 *   1. Read the current log content (if any).
 *   2. Compose new content = old + serialised entry.
 *   3. Write new content to `<path>.tmp`.
 *   4. `fs.rename(<path>.tmp, <path>)` — atomic on POSIX.
 *
 * Step 4 is the commit point. A crash between steps 3 and 4 leaves the
 * existing log untouched; the orphan temp file is detectable on the next
 * run.
 *
 * The "Known issues" section is written to the milestone file at session
 * end (only when the loop terminates with unresolved findings). It is
 * inserted just before the `* References` top-level heading, or at the
 * end of the file if no such heading exists.
 *
 * @see specs/Public/Iterative-Planning.milestones.org - IP-M10
 * @see ah-lib/guides/Iterative-Planning-Pattern.md - phase list
 */

import { promises as fs } from 'node:fs';
import path from 'node:path';

import type { Finding, IterationFindings, ReviewerReport } from './findings.js';

// =============================================================================
// Iteration-log entry shape
// =============================================================================

/**
 * The set of phase entries the iteration log records.
 *
 * Mirrors {@link import('./types.js').IterativePlanningPhase}, but split
 * `Review` and `Fix` into per-iteration variants so the log records one
 * entry per phase completion. A 3-iteration `Auto` session therefore
 * produces the following entries (in order):
 *
 *   Discovery, Draft,
 *   Review (iter 1), Fix (iter 1),
 *   Review (iter 2), Fix (iter 2),
 *   Review (iter 3), Fix (iter 3),
 *   Final Review, Report
 */
export type IterationLogPhase = 'Discovery' | 'Draft' | 'Review' | 'Fix' | 'FinalReview' | 'Report';

/**
 * A single iteration-log entry, serialised as one markdown section per
 * call to {@link appendIterationLogEntry}.
 *
 * `iteration` is 0 for `Discovery`, `Draft`, `FinalReview`, and `Report`,
 * and the 1-based iteration index for `Review` and `Fix`. This matches
 * the convention used by the phase-event stream.
 */
export interface IterationLogEntry {
  phase: IterationLogPhase;
  iteration: number;
  /** ISO 8601 timestamp (UTC). Defaults to "now" when omitted. */
  timestamp?: string;
  /**
   * Optional reviewer report attached to a `Review` or `FinalReview` entry.
   * The serialiser renders the verdict + findings list under the entry's
   * heading.
   */
  findings?: IterationFindings;
  /**
   * Free-form note rendered below the heading. Useful for `Fix` entries
   * (which can record the number of edits applied) and `Report` entries
   * (the session summary).
   */
  note?: string;
}

// =============================================================================
// Log entry serialisation
// =============================================================================

/**
 * Render a phase + iteration pair as the heading shown in the log.
 *
 * Examples:
 *   { phase: 'Discovery', iteration: 0 }    -> "Discovery"
 *   { phase: 'Review',    iteration: 2 }    -> "Review 2"
 *   { phase: 'FinalReview', iteration: 0 }  -> "Final Review"
 */
function headingFor(entry: IterationLogEntry): string {
  switch (entry.phase) {
    case 'Discovery':
      return 'Discovery';
    case 'Draft':
      return 'Draft';
    case 'Review':
      return `Review ${entry.iteration}`;
    case 'Fix':
      return `Fix ${entry.iteration}`;
    case 'FinalReview':
      return 'Final Review';
    case 'Report':
      return 'Report';
  }
}

/**
 * Render an individual finding as a single markdown list item. The format
 * is stable across iterations so a diff between two log files is readable.
 */
function renderFinding(role: ReviewerReport['role'], finding: Finding): string {
  const parts: string[] = [`**${role}** / \`${finding.kind}\``];
  if (typeof finding.line === 'number') parts.push(`line ${finding.line}`);
  if (finding.citation) parts.push(`citation: \`${finding.citation}\``);
  let body = `- ${parts.join(' · ')}`;
  if (finding.message) body += `\n  - message: ${finding.message}`;
  if (finding.quote) body += `\n  - quote: \`${finding.quote}\``;
  if (finding.proposedFix) body += `\n  - proposed fix: ${finding.proposedFix}`;
  return body;
}

/**
 * Serialise a single {@link IterationLogEntry} to the markdown block that
 * gets appended to the log file. Each entry starts with a `## ` heading
 * and ends with a trailing blank line so the next append separates
 * cleanly.
 */
export function renderIterationLogEntry(entry: IterationLogEntry): string {
  const timestamp = entry.timestamp ?? new Date().toISOString();
  const lines: string[] = [];
  lines.push(`## ${headingFor(entry)}`);
  lines.push('');
  lines.push(`- timestamp: ${timestamp}`);

  if (entry.findings) {
    const { findings } = entry;
    lines.push(`- verdict: ${findings.verdict}`);
    lines.push(
      `- structural-review: ${findings.structuralReport.status} (${findings.structuralReport.findings.length} findings)`,
    );
    lines.push(
      `- technical-review: ${findings.technicalReport.status} (${findings.technicalReport.findings.length} findings)`,
    );

    const actionable: string[] = [];
    for (const f of findings.structuralReport.findings) {
      if (f.kind !== 'CLEAN') actionable.push(renderFinding('structural-review', f));
    }
    for (const f of findings.technicalReport.findings) {
      if (f.kind !== 'CLEAN') actionable.push(renderFinding('technical-review', f));
    }
    if (actionable.length > 0) {
      lines.push('');
      lines.push('### Findings');
      lines.push('');
      for (const item of actionable) lines.push(item);
    }

    if (findings.rejectedFindings && findings.rejectedFindings.length > 0) {
      lines.push('');
      lines.push('### Rejected findings (trust-but-verify)');
      lines.push('');
      for (const rejected of findings.rejectedFindings) {
        lines.push(`- ${rejected.reason}`);
      }
    }
  }

  if (entry.note) {
    lines.push('');
    lines.push(entry.note);
  }

  lines.push('');
  return lines.join('\n');
}

// =============================================================================
// Atomic-append primitive
// =============================================================================

/**
 * Internal helper: read the existing log file (if any), append the new
 * serialised block, write the combined content to a sibling `.tmp` file,
 * and then atomically rename `.tmp` -> target. Step 4 (`fs.rename`) is
 * the commit point. A crash between steps 3 and 4 leaves the existing
 * log unchanged.
 *
 * Exported so callers (and tests) can compose multi-step writes that
 * still keep the temp-then-rename guarantee — see
 * {@link appendIterationLogEntry} which is the common case.
 */
async function atomicWriteFile(targetPath: string, content: string): Promise<void> {
  const dir = path.dirname(targetPath);
  await fs.mkdir(dir, { recursive: true });
  const tempPath = `${targetPath}.tmp`;
  await fs.writeFile(tempPath, content, 'utf8');
  await fs.rename(tempPath, targetPath);
}

/**
 * Header rendered when an iteration log is first created. Keeps the log
 * file self-describing — a downstream consumer that opens the file
 * without context can still identify what they're looking at.
 */
function renderLogHeader(): string {
  return `# Iterative-Planning Iteration Log\n\nThis file is appended to once per phase completion by the iterative-planning loop driver.\nEach entry below corresponds to one phase: Discovery, Draft, Review N, Fix N, Final Review, or Report.\n\n`;
}

/**
 * Append a single iteration-log entry to `logPath`. Creates the file with
 * a header if it does not yet exist. Writes are atomic per
 * {@link atomicWriteFile}.
 *
 * The implementation reads the current file, concatenates the new
 * serialised entry, and re-writes the whole file via the temp-then-rename
 * pattern. This trades a small amount of I/O for the strong atomicity
 * guarantee: a partial write cannot corrupt the existing log.
 *
 * @returns the absolute path of the log file written.
 */
export async function appendIterationLogEntry(
  logPath: string,
  entry: IterationLogEntry,
): Promise<string> {
  const existing = await readExistingLog(logPath);
  const header = existing === null ? renderLogHeader() : '';
  const body = existing ?? '';
  const block = renderIterationLogEntry(entry);
  const next = `${header}${body}${block}`;
  await atomicWriteFile(logPath, next);
  return logPath;
}

/**
 * Read the existing log file's contents, or `null` if the file does not
 * exist. Surfaces any other I/O error to the caller.
 */
async function readExistingLog(logPath: string): Promise<string | null> {
  try {
    return await fs.readFile(logPath, 'utf8');
  } catch (err) {
    if (isNotFoundError(err)) return null;
    throw err;
  }
}

function isNotFoundError(err: unknown): boolean {
  return (
    typeof err === 'object' &&
    err !== null &&
    'code' in err &&
    (err as { code?: string }).code === 'ENOENT'
  );
}

// =============================================================================
// Cross-session resume detection
// =============================================================================

/**
 * Resume-detection result returned by
 * {@link detectExistingIterationLog}. v1 of the iterative-planning driver
 * does not yet implement cross-session resume — the CLI is expected to
 * surface this to the user as "log exists, resume not yet supported".
 *
 *   - `none` — no log file at `<output>.iteration-log.md`. The driver may
 *     proceed to write a fresh log.
 *   - `existing` — a log file was found. The CLI should print the path
 *     and exit non-zero (or — when the user explicitly opts in — let the
 *     driver overwrite). Full resume support is a follow-up milestone.
 */
export type ResumeDetection =
  | { kind: 'none'; logPath: string }
  | { kind: 'existing'; logPath: string; size: number };

/**
 * Detect whether an iteration log already exists for `outputPath`. Pure
 * filesystem check — does not parse the log. The CLI integration in
 * `crates/ah-cli/src/plan.rs` will translate `existing` into the v1 stub
 * behaviour ("iteration log exists at `<path>`, resume not yet
 * supported"). The CLI side is a follow-up — this milestone only
 * provides the detection primitive.
 */
export async function detectExistingIterationLog(outputPath: string): Promise<ResumeDetection> {
  const logPath = iterationLogPathFor(outputPath);
  try {
    const stat = await fs.stat(logPath);
    return { kind: 'existing', logPath, size: stat.size };
  } catch (err) {
    if (isNotFoundError(err)) return { kind: 'none', logPath };
    throw err;
  }
}

/**
 * Conventional iteration-log path for a milestone file: append
 * `.iteration-log.md` to the milestone file path. See
 * `specs/Public/Iterative-Planning.md` "Outputs" section.
 */
export function iterationLogPathFor(outputPath: string): string {
  return `${outputPath}.iteration-log.md`;
}

// =============================================================================
// Known issues section
// =============================================================================

/**
 * Append a "Known issues" section to the milestone file at
 * `milestoneFilePath`, listing every unresolved finding from the final
 * loop state.
 *
 * Insertion point:
 *   - If the file contains a top-level `* References` heading, the
 *     "Known issues" section is inserted immediately before it.
 *   - Otherwise the section is appended to the end of the file.
 *
 * Each finding is rendered with its source iteration (when known via
 * {@link KnownIssueEntry.iteration}) and the reviewer verdict that
 * surfaced it. The section uses org-mode heading syntax (`* Known
 * issues`) to match the milestone file format documented at
 * `ah-lib/specs/Milestones-Files.md`.
 *
 * Writes are atomic via {@link atomicWriteFile} — a crash mid-write
 * cannot leave the milestone file in a partially-updated state.
 *
 * When the unresolved list is empty, the function is a no-op (no section
 * is added). This matches the spec: "exits the loop cleanly" produces no
 * Known issues entry.
 */
export async function writeKnownIssues(
  milestoneFilePath: string,
  unresolvedFindings: KnownIssueEntry[],
): Promise<void> {
  if (unresolvedFindings.length === 0) return;

  const existing = await fs.readFile(milestoneFilePath, 'utf8');
  const section = renderKnownIssuesSection(unresolvedFindings);
  const next = insertKnownIssuesSection(existing, section);
  await atomicWriteFile(milestoneFilePath, next);
}

/**
 * One entry in the "Known issues" section. Carries the finding plus the
 * iteration that surfaced it and the reviewer role so the section is
 * self-describing.
 */
export interface KnownIssueEntry {
  /** 1-based iteration number the finding appeared in. */
  iteration: number;
  /** Reviewer that emitted the finding. */
  role: ReviewerReport['role'];
  /** The finding itself. */
  finding: Finding;
  /**
   * Verdict associated with the iteration that surfaced the finding.
   * Used to disambiguate between cap-stop findings (`needs-fix`) and
   * final-review-pass findings (the iteration's own verdict).
   */
  verdict?: IterationFindings['verdict'];
}

/**
 * Render the "Known issues" section, with one bullet per finding. The
 * section is an org-mode top-level heading so it sits at the same level
 * as the milestone headings and the `* References` heading.
 */
function renderKnownIssuesSection(entries: KnownIssueEntry[]): string {
  const lines: string[] = [];
  lines.push('* Known issues');
  lines.push('');
  lines.push(
    '  The iterative-planning loop exited with unresolved findings. Each entry below records one finding the loop did not resolve, along with the iteration that surfaced it.',
  );
  lines.push('');
  for (const entry of entries) {
    const tags: string[] = [`iteration ${entry.iteration}`, entry.role, entry.finding.kind];
    if (entry.verdict) tags.push(`verdict: ${entry.verdict}`);
    lines.push(`  - [${tags.join(' / ')}]`);
    if (entry.finding.message) lines.push(`    - message: ${entry.finding.message}`);
    if (typeof entry.finding.line === 'number') {
      lines.push(`    - line: ${entry.finding.line}`);
    }
    if (entry.finding.quote) lines.push(`    - quote: =${entry.finding.quote}=`);
    if (entry.finding.citation) lines.push(`    - citation: =${entry.finding.citation}=`);
    if (entry.finding.proposedFix) {
      lines.push(`    - proposed fix: ${entry.finding.proposedFix}`);
    }
  }
  lines.push('');
  return lines.join('\n');
}

/**
 * Insert the rendered "Known issues" section into the milestone file
 * content. Looks for a top-level `* References` heading; if found, the
 * section is spliced in immediately before it (preserving the line
 * containing the References heading). Otherwise the section is appended
 * to the end of the file with a single trailing newline.
 *
 * The detection uses a regex that anchors `* References` to the start of
 * a line (`^\* References\b`) — sub-headings like `** References` inside
 * a milestone are not matched.
 */
function insertKnownIssuesSection(existing: string, section: string): string {
  const lines = existing.split('\n');
  const referencesIndex = lines.findIndex(line => /^\* References\b/.test(line));
  if (referencesIndex === -1) {
    // Append at the end. Make sure there's a blank line between prior
    // content and the new section.
    const trimmedTail = existing.endsWith('\n') ? existing : `${existing}\n`;
    return `${trimmedTail}\n${section}`;
  }
  // Splice the section in before the references line. Insert a blank
  // line between the prior content and the new section if the prior
  // content does not already end with one.
  const before = lines.slice(0, referencesIndex);
  const after = lines.slice(referencesIndex);
  const needsLeadingBlank = before.length > 0 && before[before.length - 1] !== '';
  const prefix = needsLeadingBlank ? `${before.join('\n')}\n\n` : `${before.join('\n')}\n`;
  return `${prefix}${section}\n${after.join('\n')}`;
}

// =============================================================================
// Convenience: build entries from an OrchestratorResult
// =============================================================================

/**
 * Convert the orchestrator's `unresolvedFindings` list into
 * {@link KnownIssueEntry} records, attaching each finding to the
 * iteration it appeared in.
 *
 * The orchestrator's `unresolvedFindings` array is a flat list of
 * {@link Finding} objects without the iteration metadata the milestone
 * file needs. This helper walks the full `iterations` history to locate
 * each finding's source iteration, falling back to the last iteration if
 * the finding cannot be matched (it could only originate from the final
 * review pass in that case).
 */
export function buildKnownIssueEntries(args: {
  iterations: IterationFindings[];
  finalReviewFindings: IterationFindings | null;
  unresolvedFindings: Finding[];
}): KnownIssueEntry[] {
  const entries: KnownIssueEntry[] = [];
  const candidates: IterationFindings[] = [...args.iterations];
  if (args.finalReviewFindings) candidates.push(args.finalReviewFindings);

  for (const finding of args.unresolvedFindings) {
    const located = locateFinding(candidates, finding);
    if (located) {
      entries.push({
        iteration: located.iter.iteration,
        role: located.role,
        finding,
        verdict: located.iter.verdict,
      });
    } else {
      // Fall back: attribute to the last iteration (matches the cap-stop
      // contract where unresolved findings come from the final iteration).
      const last = candidates[candidates.length - 1];
      entries.push({
        iteration: last?.iteration ?? 0,
        role: 'structural-review',
        finding,
        ...(last ? { verdict: last.verdict } : {}),
      });
    }
  }
  return entries;
}

function locateFinding(
  candidates: IterationFindings[],
  finding: Finding,
): { iter: IterationFindings; role: ReviewerReport['role'] } | null {
  for (const iter of candidates) {
    for (const f of iter.structuralReport.findings) {
      if (f === finding) return { iter, role: 'structural-review' };
    }
    for (const f of iter.technicalReport.findings) {
      if (f === finding) return { iter, role: 'technical-review' };
    }
  }
  return null;
}
