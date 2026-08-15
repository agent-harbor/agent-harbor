/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * The shared refinement-campaign machinery for `ah spec refine` and its
 * research/plan siblings, implementing the per-subsystem round from
 * `specs/Public/Spec-Writing.md` §"The refinement loop":
 *
 *   1. Bundle      — `ah bundle <subsystem>` emits the review pack.
 *   2. Review      — ≥2 independent reviewers, distinct persona lenses, each in
 *                    its own fresh session, on the open-ended design-review
 *                    prompt; plus a frame-challenge lens (gate signal 3).
 *   3. Triage      — an *un-primed* sub-agent dedups each finding against the
 *                    current spec, never told what proportion to expect.
 *   4. Apply       — genuinely-new findings folded in, in design-as-planned
 *                    voice, by an in-place editing session.
 *   5. Consolidate — every N rounds: remove redundancy, resolve contradictions,
 *                    ask whether the subsystem can be simplified or merged.
 *   6. Ledger+gate — record the round's signals and evaluate the normative
 *                    four-signal convergence gate.
 *
 * Round state lives in the campaign's loop state — "the Manager's own
 * scratchpad: the iteration counter, the chosen execution strategy, the last
 * reviewer set" (`Task-Orchestration-SDK.md`) — and each round is additionally
 * recorded as a durable `manager_note` milestone entry.
 */

import * as fs from 'fs';
import * as path from 'path';
import { sdk } from '@agent-harbor/sdk';
import {
  convergenceSignals,
  subsystemHasConverged,
  type LedgerRound,
  type LedgerSubsystem,
  type RefinementDomain,
} from '@agent-harbor/workflow-sdk';
import {
  renderWorkflowTemplate,
  runSession,
  runSessionsConcurrently,
  type SupervisorCompletionProbe,
} from './utils.js';
import { runAh } from './ask.js';

export { runAh };

/**
 * What the relaunch watchdog treats as "done" for a supervising-agent campaign.
 *
 * The whole difference between `--loop agentic` and `--loop smart` lives here,
 * which is why it is a named function rather than a condition inline in the
 * launch request:
 *
 * - `agentic` trusts the supervisor's own turn-end, so there is NO probe: after
 *   an unclean exit the watchdog resumes a crash, and nothing else. Wiring the
 *   ledger gate here would relaunch a supervisor that had already decided the
 *   critical findings were exhausted.
 * - `smart` makes the mechanical convergence gate the deterministic stop, so
 *   the ledger probe is wired and an unclean exit is relaunched until the gate
 *   flips.
 */
export function completionProbeFor(
  loopMode: string,
  ledgerPath: string,
): SupervisorCompletionProbe {
  return loopMode === 'smart' ? { kind: 'refinement-ledger', path: ledgerPath } : { kind: 'none' };
}

/** Consolidation cadence: a consolidation pass every N rounds, and before any
 *  convergence claim (`Spec-Writing.md` §"Consolidation is not optional"). */
export const CONSOLIDATE_EVERY = 3;

/** The spec refuses a convergence claim from fewer than this many reviewers. */
export const MIN_INDEPENDENT_REVIEWERS = 2;

/** Default persona lenses when `--reviewers` is not given. */
export const DEFAULT_REVIEWER_LENSES = ['security', 'sre', 'cost'];

export interface Reviewer {
  /** Provider or agent name, e.g. `chatgpt`, `gemini`, `claude`. */
  provider: string;
  /** Persona lens, e.g. `security`, `sre`, `cost`. */
  persona: string;
  /** The identity recorded in the ledger — one distinct perspective. */
  key: string;
}

/** Parse `--reviewers provider[:persona],…` into distinct perspectives. */
export function parseReviewers(specs: string[]): Reviewer[] {
  const reviewers = specs.map((spec, index) => {
    const [provider, persona] = spec.split(':');
    const lens = persona?.trim() || DEFAULT_REVIEWER_LENSES[index % DEFAULT_REVIEWER_LENSES.length];
    return { provider: provider.trim(), persona: lens, key: `${provider.trim()}:${lens}` };
  });
  return reviewers.filter(
    (reviewer, index) => reviewers.findIndex(other => other.key === reviewer.key) === index,
  );
}

/**
 * Step 1 — pack the subsystem into a single review submission.
 *
 * Refinement operates over named bundles produced by `ah bundle`; it never
 * shells out to a packer directly.
 */
export async function bundleSubsystem(bundleName: string, outPath: string): Promise<string> {
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  await runAh(['bundle', bundleName, '--out', outPath]);
  if (!fs.existsSync(outPath)) {
    throw new Error(`ah bundle ${bundleName} did not produce ${outPath}`);
  }
  return outPath;
}

/** Render optional operator guidance as a prompt section, or nothing. */
export function guidanceSection(guidance: string): string {
  return guidance.trim().length > 0 ? `## Operator guidance\n\n${guidance.trim()}\n` : '';
}

function reviewOutputPath(bundlePath: string, reviewerKey: string): string {
  const slug = reviewerKey.replace(/[^a-zA-Z0-9]+/g, '-');
  return path.posix.join(path.dirname(bundlePath).split(path.sep).join('/'), `review-${slug}.md`);
}

/** Read a JSON artifact a session was asked to write, tolerating its absence. */
function readJsonArtifact<T>(artifactPath: string): T | undefined {
  if (!fs.existsSync(artifactPath)) return undefined;
  try {
    return JSON.parse(fs.readFileSync(artifactPath, 'utf8')) as T;
  } catch {
    return undefined;
  }
}

export interface RoundOptions {
  projectName: string;
  bundleName: string;
  roundNumber: number;
  reviewers: Reviewer[];
  guidance: string;
  workDir: string;
  domain: RefinementDomain;
  consolidate: boolean;
}

/** Run one full refinement round and return the signals it produced. */
export async function runRefinementRound(options: RoundOptions): Promise<LedgerRound> {
  const { bundleName, roundNumber, reviewers, guidance } = options;
  const roundDir = path.join(options.workDir, bundleName, `round-${roundNumber}`);
  const bundlePath = path.join(roundDir, `${bundleName}.md`);
  const posixRoundDir = roundDir.split(path.sep).join('/');

  console.log(`Round ${roundNumber} for subsystem ${bundleName}`);

  // 1. Bundle.
  await bundleSubsystem(bundleName, bundlePath);

  // 2. Review — independent reviewers in isolated sessions, plus the
  //    frame-challenge lens that gate signal 3 is read from.
  const frameChallengePath = path.posix.join(posixRoundDir, 'frame-challenge.json');
  await runSessionsConcurrently([
    ...reviewers.map(reviewer => ({
      label: `review ${bundleName} as ${reviewer.key}`,
      request: {
        role: 'reviewer' as const,
        prompt: renderWorkflowTemplate('spec-refinement/external-design-review.md', {
          REVIEWER_PERSONA: reviewer.persona,
          BUNDLE_PATH: bundlePath,
          OUTPUT_PATH: reviewOutputPath(bundlePath, reviewer.key),
          GUIDANCE: guidanceSection(guidance),
        }),
        metadata: {
          subsystem: bundleName,
          reviewer: reviewer.key,
          phase: 'review',
          round: roundNumber,
        },
      },
    })),
    {
      label: `frame-challenge ${bundleName}`,
      request: {
        role: 'reviewer' as const,
        prompt: renderWorkflowTemplate('spec-refinement/frame-challenge.md', {
          BUNDLE_PATH: bundlePath,
          OUTPUT_PATH: frameChallengePath,
        }),
        metadata: {
          subsystem: bundleName,
          reviewer: 'frame-challenge',
          phase: 'frame-challenge',
          round: roundNumber,
        },
      },
    },
  ]);

  const frame = readJsonArtifact<{ openChallenges?: unknown[] }>(
    path.join(roundDir, 'frame-challenge.json'),
  );
  const frameChallengeOpenCount = Array.isArray(frame?.openChallenges)
    ? frame.openChallenges.length
    : 0;

  // 3. Triage — un-primed dedup against the current spec.
  const triagePath = path.posix.join(posixRoundDir, 'triage.md');
  await runSession(`triage ${bundleName}`, {
    role: 'coordinator',
    prompt: renderWorkflowTemplate('spec-refinement/unprimed-triage.md', {
      BUNDLE_PATH: bundlePath,
      REVIEW_PATHS: reviewers
        .map(reviewer => `- \`${reviewOutputPath(bundlePath, reviewer.key)}\``)
        .join('\n'),
      OUTPUT_PATH: triagePath,
      SUMMARY_PATH: triagePath.replace(/\.md$/, '.json'),
    }),
    metadata: { subsystem: bundleName, phase: 'triage', round: roundNumber },
  });

  const triage = readJsonArtifact<{ accepted?: number }>(path.join(roundDir, 'triage.json'));
  const newMustFixCount = Number(triage?.accepted ?? 0);

  // 4. Apply — only when triage actually accepted something.
  if (newMustFixCount > 0) {
    await runSession(`apply ${newMustFixCount} finding(s) to ${bundleName}`, {
      role: 'implementation',
      prompt: renderWorkflowTemplate('spec-refinement/apply-findings.md', {
        FINDINGS_PATH: triagePath,
        GUIDANCE: guidanceSection(guidance),
      }),
      metadata: { subsystem: bundleName, phase: 'apply', round: roundNumber },
    });
  } else {
    console.log('  -> no genuinely-new findings; nothing to apply');
  }

  // 5. Consolidate — every N rounds and before any convergence claim.
  let contradictionsIntroduced = 0;
  let consolidationPasses = 0;
  if (options.consolidate) {
    const consolidatePath = path.posix.join(posixRoundDir, 'consolidation.json');
    await runSession(`consolidate ${bundleName}`, {
      role: 'implementation',
      prompt: renderWorkflowTemplate('spec-refinement/consolidation.md', {
        SUBSYSTEM: bundleName,
        BUNDLE_PATH: bundlePath,
        OUTPUT_PATH: consolidatePath,
      }),
      metadata: { subsystem: bundleName, phase: 'consolidate', round: roundNumber },
    });
    consolidationPasses = 1;
    const consolidation = readJsonArtifact<{ contradictionsIntroduced?: number }>(
      path.join(roundDir, 'consolidation.json'),
    );
    contradictionsIntroduced = Number(consolidation?.contradictionsIntroduced ?? 0);
  }

  return {
    roundNumber,
    reviewers: reviewers.map(reviewer => reviewer.key),
    newMustFixCount,
    contradictionsIntroduced,
    frameChallengeOpenCount,
    roundsSinceNewMustFix: 0, // filled in by the campaign from history
    consolidationPasses,
    convergenceVerdict: 'pending',
  };
}

/** Campaign state persisted between (stateless) supervisor invocations. */
export interface CampaignState {
  version: 1;
  domain: RefinementDomain;
  project: string;
  subsystems: Record<string, LedgerRound[]>;
}

function emptyState(project: string, domain: RefinementDomain): CampaignState {
  return { version: 1, domain, project, subsystems: {} };
}

/** Read the campaign's loop state, falling back to a fresh campaign. */
export async function readCampaignState(
  project: string,
  domain: RefinementDomain,
): Promise<{ state: CampaignState; etag: string }> {
  try {
    const { stateJson, etag } = await sdk.readLoopState();
    const state = stateJson as Partial<CampaignState> | null;
    if (state && state.version === 1 && state.project === project) {
      return { state: state as CampaignState, etag };
    }
    return { state: emptyState(project, domain), etag };
  } catch (err) {
    // A campaign that cannot read its scratchpad starts over rather than
    // refusing to run — but say so, because losing the round history silently
    // would make an unconverged subsystem look brand new.
    console.warn(
      `  !! could not read the campaign loop state (starting a fresh campaign): ${(err as Error).message}`,
    );
    return { state: emptyState(project, domain), etag: '' };
  }
}

/**
 * Record a completed round: derive its `rounds_since_new_must_fix` and verdict
 * from history, persist the campaign scratchpad, and append the durable
 * manager note that makes the round auditable.
 */
export async function recordRound(
  state: CampaignState,
  etag: string,
  bundleName: string,
  round: LedgerRound,
): Promise<{ subsystem: LedgerSubsystem; etag: string }> {
  const history = state.subsystems[bundleName] ?? [];
  const previous = history.at(-1);
  round.roundsSinceNewMustFix =
    round.newMustFixCount > 0 ? 0 : (previous?.roundsSinceNewMustFix ?? 0) + 1;

  const subsystem: LedgerSubsystem = {
    milestoneId: bundleName,
    bundleName,
    status: 'in_progress',
    rounds: [...history, round],
  };
  round.convergenceVerdict = subsystemHasConverged(subsystem) ? 'converged' : 'pending';
  subsystem.status = round.convergenceVerdict === 'converged' ? 'completed' : 'in_progress';
  state.subsystems[bundleName] = subsystem.rounds;

  let nextEtag = etag;
  try {
    const written = await sdk.writeLoopState(state, etag);
    nextEtag = written.etag;
  } catch (err) {
    console.warn(`  !! could not persist loop state: ${(err as Error).message}`);
  }

  try {
    await sdk.appendMilestoneEntry({
      type: round.convergenceVerdict === 'converged' ? 'milestone_completed' : 'manager_note',
      milestoneId: bundleName,
      payload: { ...round, signals: convergenceSignals(subsystem) },
    });
  } catch (err) {
    console.warn(`  !! could not append the ledger entry: ${(err as Error).message}`);
  }

  return { subsystem, etag: nextEtag };
}

/** One-line summary of a round for the campaign log. */
export function describeRound(round: LedgerRound): string {
  return [
    `new must-fix: ${round.newMustFixCount}`,
    `contradictions: ${round.contradictionsIntroduced}`,
    `frame challenges: ${round.frameChallengeOpenCount}`,
    `clean streak: ${round.roundsSinceNewMustFix}`,
    `verdict: ${round.convergenceVerdict}`,
  ].join(', ');
}
