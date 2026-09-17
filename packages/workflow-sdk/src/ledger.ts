/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Reader for the durable refinement ledger described in
 * `specs/Public/Spec-Writing.md` §"The refinement ledger" — a milestone file in
 * which each subsystem is a tracked unit and each round records the signals the
 * normative convergence gate is evaluated against.
 *
 * This module is READ-ONLY on purpose. Ledger *writes* go through the
 * TaskOrchestrationSDK's `appendMilestoneEntry`, which the server applies by
 * parsing and re-emitting the file (see `Task-Orchestration-SDK.md`); a second
 * writer here would be a second source of truth for the on-disk format.
 *
 * The convergence FLOORS are not defined here. They live in
 * `crates/ah-domain-types/src/convergence.rs` and reach TypeScript through the
 * generated `./generated/convergence.js`, so this gate, the native ledger gate
 * (`crates/ah-cli/src/spec.rs`) and the task-graph gate
 * (`crates/ah-rest-server/src/task_graph.rs`) all move together when the floor
 * moves. Restating a floor here would re-open the M21 divergence.
 */

import {
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  MIN_ROUNDS_WITH_FINDINGS,
  MIN_SURVIVED_RE_REVIEWS,
  meetsFindingsHistoryFloor,
  roundCountsAsSurvivedReReview,
  roundRecordedAFinding,
} from './generated/convergence.js';

export { MIN_CLEAN_INDEPENDENT_REVIEWERS, MIN_ROUNDS_WITH_FINDINGS, MIN_SURVIVED_RE_REVIEWS };

/** The three refinement domains that share this ledger machinery. */
export type RefinementDomain = 'spec' | 'research' | 'plan';

/**
 * Every domain, enumerated once.
 *
 * The list exists so a caller can iterate the domains without restating them,
 * and so {@link parseRefinementDomain} can name the valid set in its refusal.
 * Adding a fourth domain here without teaching the `switch`es below is a
 * compile error, which is the point: the domain set has one home.
 */
export const REFINEMENT_DOMAINS: readonly RefinementDomain[] = ['spec', 'research', 'plan'];

/**
 * Read a refinement domain from an operator-supplied token.
 *
 * There is NO default. A refinement loop that guessed its domain would write
 * into the wrong durable ledger and review against the wrong framing while
 * reporting success — the campaign would look healthy and be measuring a
 * different artifact. `undefined` and an unrecognised token are both refusals
 * for the same reason, so a typo cannot silently become the spec domain.
 */
export function parseRefinementDomain(value: string | undefined): RefinementDomain {
  const candidate = value?.trim();
  if (candidate && (REFINEMENT_DOMAINS as readonly string[]).includes(candidate)) {
    return candidate as RefinementDomain;
  }
  throw new Error(
    `a refinement loop must be told its domain: --domain=${REFINEMENT_DOMAINS.join('|')} ` +
      `(got ${candidate === undefined ? '<missing>' : JSON.stringify(candidate)}). ` +
      "Defaulting would refine one artifact while recording into another domain's ledger.",
  );
}

/** Directory (relative to the spec/features parent) holding the ledger. */
export function ledgerDirForDomain(domain: RefinementDomain): string {
  switch (domain) {
    case 'spec':
      return '.spec-refinement';
    case 'research':
      return '.feature-discovery';
    case 'plan':
      return '.plan-refinement';
  }
}

/**
 * Column vocabulary for a domain. The ledger fields are domain-agnostic; only
 * the labels change so a completeness view reads in research vocabulary while
 * the spec view keeps its soundness vocabulary.
 */
export function ledgerVocabulary(domain: RefinementDomain): {
  newColumn: string;
  sinceColumn: string;
  verdictColumn: string;
} {
  switch (domain) {
    case 'spec':
      return {
        newColumn: 'NewMustFix',
        sinceColumn: 'RoundsSinceNewMustFix',
        verdictColumn: 'Convergence',
      };
    case 'research':
      return {
        newColumn: 'FeaturesAdded',
        sinceColumn: 'RoundsSinceNewFeature',
        verdictColumn: 'Completeness',
      };
    case 'plan':
      return {
        newColumn: 'CoherenceGaps',
        sinceColumn: 'RoundsSinceNewGap',
        verdictColumn: 'Coherence',
      };
  }
}

/** One recorded refinement round. */
export interface LedgerRound {
  roundNumber: number;
  reviewers: string[];
  newMustFixCount: number;
  contradictionsIntroduced: number;
  frameChallengeOpenCount: number;
  roundsSinceNewMustFix: number;
  consolidationPasses: number;
  convergenceVerdict: string;
  checkpointCommit?: string;
}

/** One tracked subsystem (a milestone in the ledger file). */
export interface LedgerSubsystem {
  milestoneId: string;
  bundleName: string;
  status: string;
  rounds: LedgerRound[];
}

export interface RefinementLedger {
  subsystems: LedgerSubsystem[];
}

/** The signals the normative convergence gate is evaluated against. */
export interface ConvergenceSignals {
  cleanIndependentReviewers: number;
  contradictionsIntroduced: number;
  frameChallengeOpenCount: number;
  survivedReReviews: number;
  /**
   * How many rounds in the subsystem's WHOLE history recorded a new must-fix
   * finding.
   *
   * The only signal here that is not a property of the latest round or of the
   * streak behind it, and the only one an INERT campaign cannot manufacture:
   * every other number above is at its most convergent when nothing was found.
   * See `Spec-Writing.md` §"Convergence, defined" clause 5.
   */
  roundsWithFindings: number;
}

function orgProperty(section: string, key: string): string | undefined {
  const marker = `:${key}:`;
  for (const line of section.split('\n')) {
    const trimmed = line.trim();
    if (trimmed.startsWith(marker)) {
      const value = trimmed.slice(marker.length).trim();
      return value.length > 0 ? value : undefined;
    }
  }
  return undefined;
}

function orgNumber(section: string, key: string): number {
  const raw = orgProperty(section, key);
  if (raw === undefined) return 0;
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) ? parsed : 0;
}

/**
 * Parse a refinement ledger.
 *
 * `** <id>: <bundle>` opens a subsystem; `**** Round <n>` opens a round inside
 * it. Anything else is prose the gate does not depend on.
 *
 * A milestone WITHOUT a `:subsystem:` property is not a tracked unit and is
 * dropped. Every ledger opens with an `M0: Initial refinement bootstrap`
 * milestone that has no subsystem, and treating it as one would put a
 * permanently-unconverged phantom in the status dashboard and hand the
 * refinement loops a "subsystem" there is no bundle for. This is the same rule
 * the native ledger reader applies.
 */
export function parseRefinementLedger(content: string): RefinementLedger {
  const subsystems: LedgerSubsystem[] = [];
  let current: LedgerSubsystem | undefined;
  let block: string[] = [];
  let blockKind: 'subsystem' | 'round' | undefined;
  let roundNumber = 0;

  const flush = (): void => {
    if (!blockKind || !current) {
      block = [];
      blockKind = undefined;
      return;
    }
    const section = block.join('\n');
    if (blockKind === 'subsystem') {
      current.status = orgProperty(section, 'status') ?? 'planned';
      const bundleName = orgProperty(section, 'subsystem');
      if (bundleName === undefined) {
        subsystems.splice(subsystems.indexOf(current), 1);
        current = undefined;
        block = [];
        blockKind = undefined;
        return;
      }
      current.bundleName = bundleName;
    } else {
      const reviewers = (orgProperty(section, 'reviewers') ?? '')
        .split(',')
        .map(entry => entry.trim())
        .filter(entry => entry.length > 0 && entry !== 'none');
      current.rounds.push({
        roundNumber,
        reviewers,
        newMustFixCount: orgNumber(section, 'new_must_fix_count'),
        contradictionsIntroduced: orgNumber(section, 'contradictions_introduced'),
        frameChallengeOpenCount: orgNumber(section, 'frame_challenge_open_count'),
        roundsSinceNewMustFix: orgNumber(section, 'rounds_since_new_must_fix'),
        consolidationPasses: orgNumber(section, 'consolidation_passes'),
        convergenceVerdict: orgProperty(section, 'convergence_verdict') ?? 'pending',
        checkpointCommit: orgProperty(section, 'checkpoint_commit'),
      });
    }
    block = [];
    blockKind = undefined;
  };

  for (const line of content.split('\n')) {
    const subsystemHeading = /^\*\*\s+([^:]+):\s*(.+?)\s*$/.exec(line);
    const roundHeading = /^\*{4}\s+Round\s+(\d+)\s*$/.exec(line);

    if (subsystemHeading) {
      flush();
      current = {
        milestoneId: subsystemHeading[1].trim(),
        bundleName: subsystemHeading[2].trim(),
        status: 'planned',
        rounds: [],
      };
      subsystems.push(current);
      blockKind = 'subsystem';
      continue;
    }
    if (roundHeading) {
      flush();
      roundNumber = Number.parseInt(roundHeading[1], 10);
      blockKind = 'round';
      continue;
    }
    if (blockKind) block.push(line);
  }
  flush();

  return { subsystems };
}

/**
 * Derive the convergence signals for a subsystem from its round history.
 *
 * A round that surfaced new must-fix findings resets both reviewer-cleanliness
 * and the survived-re-review streak to zero: "the reviewer had less to say" is
 * not progress, a clean round is.
 *
 * `roundsWithFindings` runs the other way, and deliberately: it is the only
 * signal a dirty round INCREASES, and it is counted over the whole history
 * rather than the tail, because clause 5 asks whether this pipeline has ever
 * produced a finding — not whether it produced one recently.
 */
export function convergenceSignals(subsystem: LedgerSubsystem): ConvergenceSignals | undefined {
  const latest = subsystem.rounds.at(-1);
  if (!latest) return undefined;

  const clean = latest.newMustFixCount === 0;
  let survived = 0;
  if (countsAsSurvivedReReview(latest)) {
    for (const round of [...subsystem.rounds].reverse()) {
      if (!countsAsSurvivedReReview(round)) break;
      survived++;
    }
  }

  return {
    cleanIndependentReviewers: clean ? new Set(latest.reviewers).size : 0,
    contradictionsIntroduced: latest.contradictionsIntroduced,
    frameChallengeOpenCount: latest.frameChallengeOpenCount,
    survivedReReviews: survived,
    roundsWithFindings: subsystem.rounds.filter(round =>
      roundRecordedAFinding(round.newMustFixCount),
    ).length,
  };
}

/**
 * Whether a round counts towards the survived-re-review streak.
 *
 * "No new must-fix findings" is NOT sufficient, and the difference is
 * load-bearing. A round whose reviewers could not be read records no findings,
 * because there were no findings to record — and if that counted as a survived
 * re-review, silence would accumulate into a convergence claim one round at a
 * time. A round only survives re-review when enough independent reviewers
 * actually came back clean, which is the same floor the final claim needs.
 *
 * The loops record only the reviewers whose verdicts they could READ
 * (`ah-lib/loops/refinement.ts`), so an unreadable reviewer shrinks this count
 * rather than inflating it.
 *
 * The rule itself is `roundCountsAsSurvivedReReview` in the generated view of
 * `crates/ah-domain-types/src/convergence.rs`; this wrapper only projects a
 * `LedgerRound` onto its two arguments.
 */
function countsAsSurvivedReReview(round: LedgerRound): boolean {
  return roundCountsAsSurvivedReReview(round.newMustFixCount, new Set(round.reviewers).size);
}

/**
 * The normative convergence gate (`Spec-Writing.md` §"Convergence gate"):
 * ≥2 independent reviewers found no new must-fix gap, the latest round
 * introduced no contradictions, the frame-challenge lens is empty, the
 * subsystem has survived ≥2 independent re-reviews, and at least one round in
 * its history recorded a finding.
 *
 * The last condition is the INERTNESS floor, and it is the only one of the five
 * that a campaign which reviewed diligently and found nothing does not already
 * satisfy. The other four all read the clean end of a round, so a pipeline whose
 * triage accepts nothing — and whose apply step, guarded by "are there
 * findings?", therefore never runs — walks straight through them: no findings,
 * no contradictions, no open challenges, a full clean streak, `:status:
 * completed`, and not one document changed. Convergence is "the reviewers find
 * nothing new AFTER rounds that found things"; without this floor the "after"
 * is unenforced and the gate certifies silence it never interpreted.
 */
export function subsystemHasConverged(subsystem: LedgerSubsystem): boolean {
  const signals = convergenceSignals(subsystem);
  if (!signals) return false;
  return (
    signals.cleanIndependentReviewers >= MIN_CLEAN_INDEPENDENT_REVIEWERS &&
    signals.contradictionsIntroduced === 0 &&
    signals.frameChallengeOpenCount === 0 &&
    signals.survivedReReviews >= MIN_SURVIVED_RE_REVIEWS &&
    meetsFindingsHistoryFloor(signals.roundsWithFindings)
  );
}

/**
 * The gate conditions a subsystem has NOT met, spelled out for an operator.
 *
 * This lives here, beside `subsystemHasConverged`, because a status display that
 * disagrees with the gate is worse than none: `ah spec status` printed
 * `clean independent reviewers: N/2` and `survived re-reviews: N/2` from
 * LITERALS — the fifth restatement of two floors that have exactly one home —
 * and would have told an operator `2/2` while the gate demanded three. Every
 * number below is the same constant the gate compares against, and every
 * comparison is the gate's own.
 *
 * Returns one line per unmet condition, and an empty array for a converged
 * subsystem.
 */
export function convergenceShortfall(signals: ConvergenceSignals): string[] {
  const lines: string[] = [];
  if (signals.cleanIndependentReviewers < MIN_CLEAN_INDEPENDENT_REVIEWERS) {
    lines.push(
      `clean independent reviewers: ${signals.cleanIndependentReviewers}/${MIN_CLEAN_INDEPENDENT_REVIEWERS} (a round that found something resets this)`,
    );
  }
  if (signals.contradictionsIntroduced > 0) {
    lines.push(`contradictions introduced last round: ${signals.contradictionsIntroduced}`);
  }
  if (signals.frameChallengeOpenCount > 0) {
    lines.push(`open frame challenges: ${signals.frameChallengeOpenCount}`);
  }
  if (signals.survivedReReviews < MIN_SURVIVED_RE_REVIEWS) {
    lines.push(`survived re-reviews: ${signals.survivedReReviews}/${MIN_SURVIVED_RE_REVIEWS}`);
  }
  if (!meetsFindingsHistoryFloor(signals.roundsWithFindings)) {
    // Phrased as the DIAGNOSIS rather than as a counter, because this shortfall
    // is the only one an operator cannot act on by running more rounds. Every
    // other line above says "not yet"; this one says "something upstream is not
    // working", and an operator who reads it as "keep going" will keep going
    // forever. The reviewers, the triage and the apply step are named because
    // they are the three places the finding can be lost.
    lines.push(
      `rounds that found anything: ${signals.roundsWithFindings}/${MIN_ROUNDS_WITH_FINDINGS} — ` +
        'no round has ever recorded a must-fix finding, so this campaign has not shown ' +
        'that its reviewers, its triage or its apply step work at all. More rounds will ' +
        'not clear this; check the review output and the triage verdicts for this bundle.',
    );
  }
  return lines;
}

/** A ledger is converged when it has subsystems and every one of them has. */
export function ledgerFullyConverged(ledger: RefinementLedger): boolean {
  return ledger.subsystems.length > 0 && ledger.subsystems.every(subsystemHasConverged);
}

/** Subsystems still needing work, in ledger order. */
export function pendingSubsystems(ledger: RefinementLedger): LedgerSubsystem[] {
  return ledger.subsystems.filter(subsystem => !subsystemHasConverged(subsystem));
}

/**
 * Whether a subsystem selector matches a bundle name.
 *
 * The dashboard's selector vocabulary is deliberately tiny — an exact name, or
 * one `*` standing for any run of characters — because it exists to narrow a
 * ledger view, not to be a second glob dialect.
 */
export function bundleMatchesGlob(glob: string, bundleName: string): boolean {
  if (glob === '*') return true;
  const star = glob.indexOf('*');
  if (star === -1) return bundleName === glob;
  const prefix = glob.slice(0, star);
  const suffix = glob.slice(star + 1);
  return bundleName.startsWith(prefix) && bundleName.endsWith(suffix);
}

/**
 * Render the `ah spec status` dashboard for a parsed ledger.
 *
 * A subsystem with no rounds shows `-`, not `0`: nothing has been measured yet,
 * and a zero would read as "measured, and clean" — the opposite of the truth.
 */
export function renderLedgerStatus(
  ledgerPath: string,
  ledger: RefinementLedger,
  domain: RefinementDomain,
  bundleGlob?: string,
): string {
  const { newColumn, sinceColumn, verdictColumn } = ledgerVocabulary(domain);
  const lines = [
    `Refinement ledger: ${ledgerPath}`,
    [
      'ID'.padEnd(8),
      'Status'.padEnd(12),
      'Subsystem'.padEnd(20),
      newColumn.padEnd(14),
      'Contradictions'.padEnd(18),
      sinceColumn.padEnd(24),
      verdictColumn,
    ].join(' '),
    '-'.repeat(115),
  ];

  const selected =
    bundleGlob === undefined
      ? ledger.subsystems
      : ledger.subsystems.filter(subsystem => bundleMatchesGlob(bundleGlob, subsystem.bundleName));

  for (const subsystem of selected) {
    const latest = subsystem.rounds.at(-1);
    const cell = (value: number | undefined): string => (value === undefined ? '-' : String(value));
    lines.push(
      [
        subsystem.milestoneId.padEnd(8),
        subsystem.status.padEnd(12),
        subsystem.bundleName.padEnd(20),
        cell(latest?.newMustFixCount).padEnd(14),
        cell(latest?.contradictionsIntroduced).padEnd(18),
        cell(latest?.roundsSinceNewMustFix).padEnd(24),
        subsystemHasConverged(subsystem) ? 'converged' : (latest?.convergenceVerdict ?? 'pending'),
      ].join(' '),
    );
  }

  return lines.join('\n');
}
