/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The pure core of `ah implement`'s fixed loops — `rigid` and `smart` — shared
 * by BOTH of their representations:
 *
 * - the script loops (`./rigid/implement.ts`, `./smart/implement.ts`, driven by
 *   `./milestone-execution.ts`), which run the phases from this process; and
 * - the shipped graph templates (`./graph/`), which run the same phases as a
 *   durable workflow run (`specs/Graph-Workflows.md` §"Loop modes and shipped
 *   graphs", milestone GW5), with this module bundled into the template's
 *   step script.
 *
 * Everything a phase SENDS or DECIDES is computed here, from the prompt
 * template TEXTS rather than from files this module reads itself, so the two
 * representations cannot drift: the same template text and the same variables
 * give byte-identical prompts, and the same report files give the same
 * decision. That is what "choice of representation must not change default
 * behavior or add LLM cost" requires, and what the parity test
 * (`e2e_gw_rigid_smart_behavioral_parity`) checks end to end.
 *
 * It imports no SDK and reads no ah-lib asset: the template texts are resolved
 * by the caller (through the `--ah-lib` / `--ah-lib-overlay` order, see
 * `readAhLibAsset` in `./utils.ts`), and the graph's step script runs with no
 * SDK credential at all (a script execution is given none).
 */

import * as fs from 'fs';
import * as path from 'path';
import { parseStatusFileFromPath } from '@agent-harbor/milestones-file';
import { renderTemplate, unresolvedPlaceholders } from '@agent-harbor/workflow-sdk';

/** Distinct lenses handed to the independent reviewers of a milestone. */
export const REVIEW_LENSES = ['correctness and completeness', 'design, risk and maintainability'];

/** Implement→review cycles per milestone before the loop gives up on it. */
export const DEFAULT_MAX_ITERATIONS = 5;
/** Independent reviewers per review round. */
export const DEFAULT_REVIEWERS = 2;
/** Consecutive `NEW_REVIEW_ROUND` decisions tolerated before re-implementing. */
export const MAX_REVIEW_ROUNDS = 3;

/**
 * The most reviewers a smart Manager's `widen-review` may reach.
 *
 * An unbounded reviewer count is a budget hole rather than a judgement: each
 * reviewer is a full agent session, and a Manager that answered "how many?" with
 * a large number would multiply the cost of every remaining iteration.
 */
export const WIDEN_REVIEW_CEILING = 4;

/**
 * What the supervisor is told about where the reviewers' fixes are when they
 * worked in the campaign's own checkout (the default, in-place review).
 */
export const IN_PLACE_MERGE_REPORT =
  'The reviewers worked in this checkout, so anything they fixed is already here.';

/** The prompt templates a fixed loop renders, as paths under `ah-lib/workflows/`. */
export const MILESTONE_TEMPLATES = {
  implementation: 'milestone-execution/implementation.md',
  coordination: 'milestone-execution/coordination.md',
  review: 'milestone-execution/review.md',
  supervision: 'milestone-execution/supervision.md',
  heartbeat: 'milestone-execution/manager-heartbeat.md',
} as const;

/** The review harness every reviewer prompt starts with, under `ah-lib/`. */
export const REVIEW_HARNESS_ASSET = ['review-agents', 'Shared-Review-Harness.md'] as const;

/** What the supervisor may decide after a review round. */
export type SupervisorAction = 'CONTINUE' | 'NEW_REVIEW_ROUND' | 'COMPLETE';

export interface SupervisorDecision {
  action: SupervisorAction;
  rationale?: string;
}

/** What the smart Manager may decide between iterations. */
export interface HeartbeatDecision {
  action: 'continue' | 'steer' | 'widen-review' | 'stop';
  guidance?: string;
  reviewers?: number;
  rationale?: string;
}

// ---------------------------------------------------------------------------
// Rendering
// ---------------------------------------------------------------------------

/**
 * Substitute `vars` into a prompt template's text, refusing to leave a
 * placeholder behind.
 *
 * `name` only labels the refusal. A prompt that reaches an agent still
 * containing `{{OUTPUT_PATH}}` produces confidently wrong work, and the failure
 * is far cheaper to see here.
 */
export function renderTemplateText(
  name: string,
  text: string,
  vars: Record<string, string>,
): string {
  const rendered = renderTemplate(text, vars);
  const unresolved = unresolvedPlaceholders(rendered);
  if (unresolved.length > 0) {
    throw new Error(`workflows/${name} left placeholders unsubstituted: ${unresolved.join(', ')}`);
  }
  return rendered;
}

/**
 * Drop a leading YAML front-matter block, tolerating a UTF-8 BOM before it.
 *
 * The BOM is written as the escape `\uFEFF` rather than as the character
 * itself: a literal U+FEFF is invisible in every editor and diff, so a stray
 * deletion would silently turn a BOM'd document back into a prompt beginning
 * with `---`.
 */
export function stripLeadingFrontMatter(doc: string): string {
  return doc.replace(/^\uFEFF?---\r?\n[\s\S]*?\r?\n---\r?\n/, '');
}

/**
 * The Shared Review Harness, rendered for one report path, from its text.
 *
 * The substitution is a literal replace-all of the exact token
 * `${output_file}` — byte-for-byte what the retired Rust composer did — and
 * deliberately not `renderTemplate`, whose second spelling pass could
 * substitute a path that itself contained a placeholder spelling. See
 * `renderSharedReviewHarness` in `./utils.ts`.
 */
export function composeSharedReviewHarness(harnessText: string, outputFile: string): string {
  return stripLeadingFrontMatter(harnessText.split('${output_file}').join(outputFile)).trim();
}

/** The harness for `outputFile` followed by a reviewer's role section. */
export function composeReviewHarness(
  harnessText: string,
  outputFile: string,
  rolePrompt: string,
): string {
  return `${composeSharedReviewHarness(harnessText, outputFile)}\n\n${rolePrompt.trimStart()}`;
}

/** Render optional operator guidance as a prompt section, or nothing. */
export function guidanceSection(guidance: string): string {
  return guidance.trim().length > 0 ? `## Operator guidance\n\n${guidance.trim()}\n` : '';
}

/** A Markdown bullet list, or `empty` when there is nothing to list. */
export function bulletList(items: string[], empty: string): string {
  return items.length > 0 ? items.map(item => `- ${item}`).join('\n') : empty;
}

// ---------------------------------------------------------------------------
// Where an iteration writes
// ---------------------------------------------------------------------------

/** The milestone and iteration an artifact path belongs to. */
export interface IterationPlace {
  /** The campaign's artifact directory, absolute (`--work-dir`). */
  workDir: string;
  milestoneId: string;
  iteration: number;
}

/** `<workDir>/<milestone>/iteration-<n>`, in the platform's own spelling. */
export function iterationDir(place: IterationPlace): string {
  return path.join(place.workDir, String(place.milestoneId), `iteration-${place.iteration}`);
}

/**
 * The iteration directory with forward slashes — the spelling every path an
 * AGENT is shown uses, so a prompt reads the same on every platform.
 */
export function posixIterationDir(place: IterationPlace): string {
  return iterationDir(place).split(path.sep).join('/');
}

/** Where each of `reviewers` writes its report this iteration, in reviewer order. */
export function reviewReportPaths(place: IterationPlace, reviewers: number): string[] {
  const dir = posixIterationDir(place);
  return Array.from({ length: reviewers }, (_, i) => path.posix.join(dir, `review-${i + 1}.json`));
}

/** Where the supervisor writes its decision this iteration (agent spelling). */
export function supervisorDecisionPath(place: IterationPlace): string {
  return path.posix.join(posixIterationDir(place), 'supervisor.json');
}

/** Where the smart Manager writes its decision this iteration (agent spelling). */
export function heartbeatDecisionPath(place: IterationPlace): string {
  return path.posix.join(posixIterationDir(place), 'heartbeat.json');
}

// ---------------------------------------------------------------------------
// The phases' prompts
// ---------------------------------------------------------------------------

/** The milestone a phase works on. */
export interface MilestoneRef {
  id: string;
  name?: string;
}

/** The implementation phase's prompt. */
export function implementationPrompt(
  template: string,
  milestone: MilestoneRef,
  file: string,
  guidance: string,
): string {
  return renderTemplateText(MILESTONE_TEMPLATES.implementation, template, {
    MILESTONE_ID: String(milestone.id),
    MILESTONE_NAME: milestone.name ?? '',
    MILESTONE_FILE: file,
    GUIDANCE: guidanceSection(guidance),
  });
}

/** The coordination (audit) phase's prompt. */
export function coordinationPrompt(
  template: string,
  milestone: MilestoneRef,
  file: string,
): string {
  return renderTemplateText(MILESTONE_TEMPLATES.coordination, template, {
    MILESTONE_ID: String(milestone.id),
    MILESTONE_FILE: file,
  });
}

/**
 * Reviewer `index`'s role section: the milestone lens, plus — for a reviewer
 * that works in a workspace of its own — the briefing naming the branch its
 * commits are collected onto (empty in place).
 */
export function reviewRolePrompt(
  template: string,
  milestone: MilestoneRef,
  file: string,
  index: number,
  workspaceBriefing: string,
): string {
  return renderTemplateText(MILESTONE_TEMPLATES.review, template, {
    MILESTONE_ID: String(milestone.id),
    MILESTONE_FILE: file,
    REVIEW_LENS: REVIEW_LENSES[index % REVIEW_LENSES.length],
    WORKSPACE: workspaceBriefing,
  });
}

/** Reviewer `index`'s whole prompt: the harness for its report, then its role section. */
export function reviewerPrompt(
  harness: string,
  template: string,
  milestone: MilestoneRef,
  file: string,
  index: number,
  reportPath: string,
  workspaceBriefing: string,
): string {
  return composeReviewHarness(
    harness,
    reportPath,
    reviewRolePrompt(template, milestone, file, index, workspaceBriefing),
  );
}

/** The supervision phase's prompt. */
export function supervisionPrompt(
  template: string,
  milestone: MilestoneRef,
  reviewPaths: string[],
  mergeReport: string,
  decisionPath: string,
): string {
  return renderTemplateText(MILESTONE_TEMPLATES.supervision, template, {
    MILESTONE_ID: String(milestone.id),
    REVIEW_PATHS: reviewPaths.map(p => `- \`${p}\``).join('\n'),
    MERGE_REPORT: mergeReport,
    OUTPUT_PATH: decisionPath,
  });
}

/** What the plan still records as outstanding for a milestone. */
export interface OutstandingWork {
  deliverables: string[];
  verification: string[];
}

/**
 * Re-read the plan for what is still open on a milestone.
 *
 * The Manager is mostly stateless by design: it is handed the plan's own record
 * of what is left rather than a transcript of the campaign, so its judgement is
 * reproducible from the milestone file. Re-read on every heartbeat — the
 * coordinator turn ticks deliverables, and a stale snapshot would ask the
 * Manager to judge work that is already done.
 *
 * Parsed with the SAME relaxation the campaign started under
 * (`implementContextFromArgs`). A stricter re-read here would throw partway
 * through a campaign the loop had already accepted the plan for. Whether prose
 * sections are required is a decision for the entry point, taken once.
 */
export async function readOutstandingWork(
  file: string,
  milestoneId: string,
): Promise<OutstandingWork> {
  const plan = await parseStatusFileFromPath(file, { requireProseSections: false });
  const current = plan.milestones.find(m => m.id === milestoneId);
  return {
    deliverables: (current?.deliverables ?? []).filter(d => !d.completed).map(d => d.description),
    verification: (current?.verification ?? [])
      .filter(v => v.status !== 'passing')
      .map(v => `${v.testName} (${v.status})`),
  };
}

/** The smart Manager's heartbeat prompt. */
export function heartbeatPrompt(
  template: string,
  milestone: MilestoneRef,
  file: string,
  iteration: number,
  maxIterations: number,
  decision: SupervisorDecision,
  outstanding: OutstandingWork,
  decisionPath: string,
): string {
  return renderTemplateText(MILESTONE_TEMPLATES.heartbeat, template, {
    MILESTONE_ID: String(milestone.id),
    MILESTONE_FILE: file,
    ITERATION: String(iteration),
    MAX_ITERATIONS: String(maxIterations),
    SUPERVISOR_ACTION: decision.action,
    SUPERVISOR_RATIONALE: decision.rationale ? ` — ${decision.rationale}` : '',
    OUTSTANDING_DELIVERABLES: bulletList(outstanding.deliverables, '(every deliverable is ticked)'),
    OUTSTANDING_VERIFICATION: bulletList(outstanding.verification, '(every criterion is passing)'),
    OUTPUT_PATH: decisionPath,
  });
}

// ---------------------------------------------------------------------------
// Decisions
// ---------------------------------------------------------------------------

/**
 * Read the supervisor's decision, defaulting to `CONTINUE`.
 *
 * A missing or unreadable decision keeps the loop working: it can neither
 * close a milestone (only the gate does) nor end the campaign early.
 */
export function readSupervisorDecision(decisionPath: string): SupervisorDecision {
  if (!fs.existsSync(decisionPath)) return { action: 'CONTINUE' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as {
      action?: string;
      rationale?: string;
    };
    const action = String(parsed.action ?? '').toUpperCase();
    if (action === 'COMPLETE' || action === 'NEW_REVIEW_ROUND' || action === 'CONTINUE') {
      return parsed.rationale ? { action, rationale: parsed.rationale } : { action };
    }
  } catch {
    /* fall through */
  }
  return { action: 'CONTINUE' };
}

/**
 * What a review round's decision means for the loop.
 *
 * A supervisor that keeps asking for another review round must not spin
 * forever: after {@link MAX_REVIEW_ROUNDS} rounds the milestone goes back to
 * the implementer (`CONTINUE`), which is what `exhausted` reports.
 */
export function reviewRoundOutcome(
  decision: SupervisorDecision,
  reviewRound: number,
): { again: boolean; exhausted: boolean; decision: SupervisorDecision } {
  if (decision.action !== 'NEW_REVIEW_ROUND') {
    return { again: false, exhausted: false, decision };
  }
  if (reviewRound >= MAX_REVIEW_ROUNDS) {
    return { again: false, exhausted: true, decision: { action: 'CONTINUE' } };
  }
  return { again: true, exhausted: false, decision };
}

/** A Shared Review Harness report, as a reviewer wrote it. */
export interface ReviewReport {
  summary?: string;
  fixes_applied?: Array<{ path?: string; description?: string; verification?: string }>;
  blocking_issues?: Array<{ path?: string; description?: string; why_unfixed?: string }>;
  warnings?: Array<{ path?: string; description?: string; suggestion?: string }>;
  verdict?: string;
}

/** What a whole review round produced, counted from the reports themselves. */
export interface ReviewRoundSummary {
  fixes: number;
  blocking: number;
  warnings: number;
  /** Reports the loop expected and did not find, or could not parse. */
  unreadable: number;
}

/**
 * Read one reviewer's report, or nothing.
 *
 * `null` for a missing or malformed file rather than a throw or an empty
 * report: the SUPERVISOR is what decides on the round, and a loop that turned
 * an unreadable verdict into a clean one would be manufacturing the verdict.
 */
export function readReviewReport(reportPath: string): ReviewReport | null {
  if (!fs.existsSync(reportPath)) return null;
  try {
    const parsed = JSON.parse(fs.readFileSync(reportPath, 'utf8')) as unknown;
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return null;
    return parsed as ReviewReport;
  } catch {
    return null;
  }
}

/**
 * Count what a round actually produced, keeping a finding that was FIXED apart
 * from one that is still blocking (the harness schema separates them).
 */
export function summarizeReviewRound(reportPaths: string[]): ReviewRoundSummary {
  const summary: ReviewRoundSummary = { fixes: 0, blocking: 0, warnings: 0, unreadable: 0 };
  for (const reportPath of reportPaths) {
    const report = readReviewReport(reportPath);
    if (!report) {
      summary.unreadable += 1;
      continue;
    }
    summary.fixes += report.fixes_applied?.length ?? 0;
    summary.blocking += report.blocking_issues?.length ?? 0;
    summary.warnings += report.warnings?.length ?? 0;
  }
  return summary;
}

/** The line both representations print for a counted round. */
export function reviewRoundLine(counted: ReviewRoundSummary): string {
  return (
    `  reviewers: ${counted.fixes} fix(es) applied, ${counted.blocking} still blocking, ` +
    `${counted.warnings} warning(s)` +
    (counted.unreadable ? `, ${counted.unreadable} report(s) unreadable` : '')
  );
}

/**
 * Read the Manager's decision, defaulting to `continue`.
 *
 * A missing, unreadable or unrecognised decision means the loop keeps its shape
 * and runs another iteration. That is the safe default in both directions: it
 * cannot stop work the operator asked for, and it cannot claim anything, because
 * no `action` this function returns closes a milestone.
 */
export function readHeartbeatDecision(decisionPath: string): HeartbeatDecision {
  if (!fs.existsSync(decisionPath)) return { action: 'continue' };
  try {
    const parsed = JSON.parse(fs.readFileSync(decisionPath, 'utf8')) as HeartbeatDecision;
    if (
      parsed.action === 'continue' ||
      parsed.action === 'steer' ||
      parsed.action === 'widen-review' ||
      parsed.action === 'stop'
    ) {
      return parsed;
    }
  } catch {
    /* fall through */
  }
  return { action: 'continue' };
}

/** The part of a campaign a Manager's decision may change. */
export interface HeartbeatState {
  guidance: string;
  reviewerCount: number;
}

/** What a Manager's decision does to the campaign. */
export interface HeartbeatOutcome {
  next: 'continue' | 'stop';
  state: HeartbeatState;
  /** The steering guidance took effect. */
  steered: boolean;
  /** The reviewer roster grew (to `state.reviewerCount`). */
  widened: boolean;
}

/**
 * Apply a Manager's decision to the campaign state, without side effects.
 *
 * The Manager may keep the loop going, steer the next implementer turn, or
 * widen the review; it may not invent a step, shrink the review below what the
 * operator asked for, or close a milestone. `stop` ends the work and never
 * claims it succeeded.
 */
export function nextHeartbeatState(
  state: HeartbeatState,
  decision: HeartbeatDecision,
): HeartbeatOutcome {
  if (decision.action === 'stop') {
    return { next: 'stop', state, steered: false, widened: false };
  }
  let { guidance, reviewerCount } = state;
  let steered = false;
  let widened = false;
  if (decision.action === 'steer' && decision.guidance?.trim()) {
    guidance = decision.guidance.trim();
    steered = true;
  }
  if (decision.action === 'widen-review') {
    // A Manager may ask for MORE perspectives; it may not ask for fewer. Letting
    // it shrink the roster would let it walk a milestone past review by asking
    // for less of it — the one direction the count exists to prevent.
    const requested = Math.max(reviewerCount + 1, decision.reviewers ?? 0);
    const next = Math.min(WIDEN_REVIEW_CEILING, requested);
    if (next > reviewerCount) {
      reviewerCount = next;
      widened = true;
    }
  }
  return { next: 'continue', state: { guidance, reviewerCount }, steered, widened };
}

/** The line both representations print for a Manager's decision. */
export function heartbeatLine(decision: HeartbeatDecision): string {
  return `  manager: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`;
}

/** The lines both representations print for what a Manager's decision changed. */
export function heartbeatEffectLines(outcome: HeartbeatOutcome): string[] {
  const lines: string[] = [];
  if (outcome.steered) lines.push('  next implementer turn is steered by the Manager.');
  if (outcome.widened) {
    lines.push(`  reviewers widened to ${outcome.state.reviewerCount} for the next iteration.`);
  }
  return lines;
}

/** The line both representations print for a supervisor's decision. */
export function supervisorLine(decision: SupervisorDecision): string {
  return `  supervisor: ${decision.action}${decision.rationale ? ` — ${decision.rationale}` : ''}`;
}

/** The refusal both representations end a campaign with when a milestone stays open. */
export function unclosedMilestoneMessage(milestoneId: string, maxIterations: number): string {
  return `Milestone ${milestoneId} did not close after ${maxIterations} iteration(s).`;
}
