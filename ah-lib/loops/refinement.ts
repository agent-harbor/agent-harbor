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
 *                    its own fresh incognito chat, on the open-ended design-review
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
 * ## The guardrails, and which side of the seam each lives on
 *
 * A round is not just its steps: it is the checks that stand between a
 * well-meaning model and a destroyed specification. Every one of them is
 * applied here.
 *
 * - **Review modality and isolation** — each reviewer is dispatched through
 *   `ah ask` with `incognito: true` and its OWN provider, so two lenses are two
 *   genuinely independent perspectives in two fresh chats rather than one model
 *   talking to itself. A spawned sub-session cannot express "which provider" or
 *   "which thinking modality" at all, which is why review dispatch is `ask()`.
 * - **On-topic reviews** (`reviewIsOnTopic`) — a reviewer that wandered onto a
 *   different subsystem is re-asked once, then the round fails rather than
 *   feeding the gate evidence about the wrong thing.
 * - **The gutting floor** (`assertNotGutted`) and the **design-as-planned voice
 *   lint** (`designVoiceViolations`) — applied to every document the apply and
 *   consolidation steps touch. The voice lint drives a BOUNDED repair pass
 *   before it becomes fatal, so one changelog slip does not discard an
 *   otherwise-complete round.
 * - **Contradiction accounting** (`contradictoryKeys`) — the single-source-of-
 *   truth key set is snapshotted before the round and after it, and only keys
 *   that became contradictory BECAUSE of this round are charged to it.
 * - **Delivery** — the per-round checkpoint is `ah spec checkpoint`, which
 *   honours `--delivery` (including the `no-commit` sentinel). Branch creation
 *   and pull-request preparation are campaign-level working-copy operations and
 *   stay with the `ah spec refine` front-end.
 * - **The durable ledger** — written by `ah spec record-round`. The org format
 *   is the convergence gate's substrate and has exactly one writer.
 */

import * as fs from 'fs';
import * as path from 'path';
import { sdk } from '@agent-harbor/sdk';
import {
  assertNotGutted,
  bundleTopic,
  contradictoryKeys,
  convergenceSignals,
  designVoiceViolations,
  lintDesignAsPlannedVoice,
  MIN_CLEAN_INDEPENDENT_REVIEWERS,
  newlyIntroducedContradictions,
  parseRefinementLedger,
  reviewIsOnTopic,
  subsystemHasConverged,
  type BundleTopic,
  type LedgerRound,
  type LedgerSubsystem,
  type RefinementDomain,
  type TriagedFinding,
} from '@agent-harbor/workflow-sdk';
import {
  flagBool,
  flagList,
  flagOptional,
  flagString,
  domainFraming,
  ledgerPathFromArgs,
  renderWorkflowTemplate,
  runSession,
  type ParsedArgs,
  type SupervisorCompletionProbe,
} from './utils.js';
import { askOne, askStructured, runAh, type AskOptions } from './ask.js';

export { runAh };

/**
 * What the relaunch watchdog treats as "done" for a supervising-agent campaign.
 *
 * The whole difference between `--loop agentic` and a gate-driven supervising
 * campaign lives here, which is why it is a named function rather than a
 * condition inline in the launch request:
 *
 * - `agentic` trusts the supervisor's own turn-end, so there is NO probe: after
 *   an unclean exit the watchdog resumes a crash, and nothing else. Wiring the
 *   ledger gate here would relaunch a supervisor that had already decided the
 *   critical findings were exhausted.
 * - a gate-driven mode makes the mechanical convergence gate the deterministic
 *   stop, so the ledger probe is wired and an unclean exit is relaunched until
 *   the gate flips.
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

/**
 * The spec refuses a convergence claim from fewer than this many reviewers.
 *
 * An ALIAS, not a second definition. The floor lives in
 * `crates/ah-domain-types/src/convergence.rs` and reaches TypeScript through the
 * generated module `@agent-harbor/workflow-sdk` re-exports, so the round's
 * eligibility check here and the durable gate that closes the campaign cannot
 * drift apart. The name is kept because this loop's error messages and its
 * roster resolution read in "independent reviewers" vocabulary.
 */
export const MIN_INDEPENDENT_REVIEWERS = MIN_CLEAN_INDEPENDENT_REVIEWERS;

/** Default persona lenses when `--reviewers` is not given. */
export const DEFAULT_REVIEWER_LENSES = ['security', 'sre', 'cost'];

/**
 * Last-resort roster when nothing else names one.
 *
 * It is deliberately NOT what a campaign started from `ah spec refine` uses: the
 * CLI resolves the roster from real provider discovery and forwards it as
 * `--reviewers`, so two reviewers are two MODELS. This fallback only applies to
 * a loop invoked by hand (`ah exec spec refine` with no roster), where no
 * discovery has happened, and it is two personas on ONE provider — which
 * `resolveReviewers` warns about, loudly, because that is the correlated case
 * the ≥2 floor exists to defeat.
 */
export const FALLBACK_REVIEWER_PROVIDER = 'claude';

/**
 * How many times the apply path asks for history-voice lines to be rephrased
 * before failing the round. Two is enough for a cooperative agent; more just
 * burns tokens on a model that will not comply.
 */
export const MAX_VOICE_REPAIR_PASSES = 2;

/** How many times an off-topic reviewer is re-asked before the round fails. */
const MAX_REVIEW_ATTEMPTS = 2;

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
 * Step 1 — pack the subsystems into review submissions, and name them.
 *
 * `ah spec bundle` is the refinement round's bundle resolution: configured
 * bundles are packed by `ah bundle` (selected by the glob when one is given),
 * and a project with no configured bundles falls back to a single synthesized
 * `full-spec` pack over its documents. Both halves are one native decision, so
 * a campaign started from the CLI and a campaign resumed by a loop refine the
 * same units under the same names.
 *
 * Returns the bundle names written into `outDir` as `<name>.md`.
 */
export async function resolveBundles(
  ctx: CampaignContext,
  bundleGlob: string | undefined,
  outDir: string,
): Promise<string[]> {
  fs.mkdirSync(outDir, { recursive: true });
  const args = ['spec', 'bundle', `--project-dir=${ctx.projectDir}`, `--out-dir=${outDir}`];
  if (bundleGlob) args.push(bundleGlob);
  const stdout = await runAh(args);
  const line = stdout.trim().split('\n').pop() ?? '[]';
  const names = JSON.parse(line) as string[];
  if (names.length === 0) {
    throw new Error(`\`ah spec bundle\` resolved no subsystems for ${ctx.projectDir}`);
  }
  return names;
}

/** Pack ONE named subsystem into `outDir`, returning the bundle's path. */
export async function bundleSubsystem(
  ctx: CampaignContext,
  bundleName: string,
  outDir: string,
): Promise<string> {
  await resolveBundles(ctx, bundleName, outDir);
  const bundlePath = path.join(outDir, `${bundleName}.md`);
  if (!fs.existsSync(bundlePath)) {
    throw new Error(`\`ah spec bundle ${bundleName}\` did not produce ${bundlePath}`);
  }
  return bundlePath;
}

/** Render optional operator guidance as a prompt section, or nothing. */
export function guidanceSection(guidance: string): string {
  return guidance.trim().length > 0 ? `## Operator guidance\n\n${guidance.trim()}\n` : '';
}

function reviewerSlug(reviewerKey: string): string {
  return reviewerKey.replace(/[^a-zA-Z0-9]+/g, '-');
}

/** The campaign-wide context every round runs in. */
export interface CampaignContext {
  projectName: string;
  /** Directory the specification documents themselves live in. */
  projectDir: string;
  /** The durable refinement ledger this campaign records into. */
  ledgerPath: string;
  /** Where bundles, reviews and round artifacts are written. */
  workDir: string;
  domain: RefinementDomain;
  guidance: string;
  /** `commit | no-commit | branch | pr` — how applied edits reach the operator. */
  delivery: string;
  /**
   * The agent every SESSION this campaign spawns runs — apply, voice repair,
   * consolidation, and the smart loop's Manager heartbeat.
   *
   * Distinct from the reviewer roster on purpose. `--reviewers` names one
   * provider per LENS, because two lenses are two independent perspectives and
   * the convergence gate counts them; the campaign's own editing sessions are
   * not a perspective, they are the campaign doing its work, and there is
   * exactly one of them at a time. Left unset they fell back to the daemon's
   * default agent, so `ah spec refine --agent codex` reviewed with codex and
   * then EDITED with Claude without saying so — the same shape of defect
   * `ah implement --agent` and `ah design --loop agentic --agent` both had.
   */
  agent?: string;
  /** Provider selection and thinking modality for every review dispatch. */
  ask: AskOptions;
}

/**
 * Build the campaign context every round runs in from the loop's arguments.
 *
 * `--include` is deliberately NOT forwarded to the review dispatches: in a
 * refinement campaign the reviewer roster IS the provider selection, and one
 * reviewer per `ask` is what makes two lenses two independent perspectives.
 * `--exclude` still applies, because "never ask this provider" is a campaign-wide
 * statement rather than a per-reviewer one.
 */
export function campaignContextFromArgs(
  args: ParsedArgs,
  domain: RefinementDomain,
): CampaignContext {
  const projectName = flagString(args, 'project-name', 'unknown');
  const outputDir = flagString(args, 'output-dir', 'specs');
  const projectDir = path.resolve(
    flagString(args, 'project-dir', path.join(outputDir, projectName)),
  );
  const modality: AskOptions['modality'] = flagBool(args, 'instant')
    ? 'instant'
    : flagBool(args, 'deep-research')
      ? 'deep-research'
      : 'deep-think';

  const ask: AskOptions = {
    withAgents: flagBool(args, 'with-agents'),
    onlyAgents: flagBool(args, 'only-agents'),
    allowLogin: flagBool(args, 'allow-login'),
    exclude: flagList(args, 'exclude'),
    modality,
  };
  const browserProfile = flagOptional(args, 'browser-profile');
  if (browserProfile) ask.browserProfile = browserProfile;
  const timeout = flagOptional(args, 'timeout');
  if (timeout) ask.timeoutSeconds = Number(timeout);
  const agent = flagString(args, 'agent', '').trim();

  return {
    projectName,
    projectDir,
    ledgerPath: path.resolve(ledgerPathFromArgs(args, domain)),
    workDir: path.resolve(
      flagString(args, 'work-dir', path.join('.ah', `${domain}-refinement`, projectName)),
    ),
    domain,
    guidance: flagString(args, 'guidance', ''),
    delivery: flagString(args, 'delivery', 'commit'),
    ...(agent ? { agent } : {}),
    ask,
  };
}

/**
 * The `agent` field a campaign session is spawned with, or nothing.
 *
 * Spelled once so every session in the campaign is pinned the same way, and so
 * an UNSET campaign agent stays absent from the request rather than travelling
 * as an empty string — the SDK treats an unknown agent name as a 400, and `""`
 * is an unknown name.
 */
export function sessionAgentOf(ctx: CampaignContext): { agent?: string } {
  return ctx.agent ? { agent: ctx.agent } : {};
}

/**
 * The distinct PROVIDERS a roster spans — the axis correlated blind spots run
 * along.
 *
 * The convergence gate counts distinct reviewer *keys*, so `claude:security` and
 * `claude:sre` satisfy it. `Spec-Writing.md` §"Reviewer diversity and isolation"
 * treats that as the FALLBACK ("different model families where possible, and,
 * failing that, the same model run with different framings"), never the default,
 * so the loop has to be able to tell the two apart.
 */
export function distinctProviders(reviewers: Reviewer[]): Set<string> {
  return new Set(reviewers.map(reviewer => reviewer.provider));
}

/**
 * The reviewer roster.
 *
 * `--reviewers` is the roster whenever it is given, and a campaign started from
 * `ah spec refine` always gives one: the CLI resolves it from real provider
 * discovery (`resolve_review_providers`) and forwards it, so the default is
 * discovery-backed rather than hard-coded. Only a loop invoked by hand with no
 * roster reaches {@link FALLBACK_REVIEWER_PROVIDER}, and that case is warned
 * about rather than passed off as equivalent.
 */
export function resolveReviewers(args: ParsedArgs): Reviewer[] {
  const specs = flagList(args, 'reviewers');
  const reviewers = parseReviewers(
    specs.length > 0
      ? specs
      : DEFAULT_REVIEWER_LENSES.slice(0, MIN_INDEPENDENT_REVIEWERS).map(
          lens => `${FALLBACK_REVIEWER_PROVIDER}:${lens}`,
        ),
  );
  if (reviewers.length < MIN_INDEPENDENT_REVIEWERS) {
    throw new Error(
      `A convergence claim needs at least ${MIN_INDEPENDENT_REVIEWERS} independent reviewers ` +
        `(correlated blind spots); got ${reviewers.length}. Pass --reviewers provider[:persona],…`,
    );
  }
  warnIfCorrelatedRoster(reviewers, specs.length === 0);
  return reviewers;
}

/**
 * Say so, loudly, when a roster's "independent" perspectives all come from one
 * model.
 *
 * The gate counts them as two, and the spec permits it as a fallback, so this
 * cannot be an error without refusing a documented configuration. What it must
 * not be is silent: a convergence claim reached from two personas on one model
 * is weaker evidence than one reached from two models, and the operator is the
 * only one who can decide whether that is good enough. The roster itself is
 * recorded per round in the durable ledger (`:reviewers:`), so the claim stays
 * auditable after the fact.
 */
export function warnIfCorrelatedRoster(reviewers: Reviewer[], defaulted: boolean): void {
  const providers = distinctProviders(reviewers);
  if (providers.size >= MIN_INDEPENDENT_REVIEWERS) return;
  console.warn(
    `  !! reviewer roster ${reviewers.map(r => r.key).join(', ')} spans ${providers.size} ` +
      'provider(s): these lenses share one model, so a convergence reached from them measures ' +
      'only that model\'s blind spots — which is the correlation the ">=2 independent reviewers" ' +
      'floor exists to defeat. The roster is recorded per round in the ledger, so the claim is ' +
      `auditable.${defaulted ? ' Pass --reviewers provider-a,provider-b to use two models.' : ''}`,
  );
}

/** The current contradictory-key set for the documents a bundle names. */
export function subsystemContradictoryKeys(projectDir: string, topic: BundleTopic): Set<string> {
  const documents: string[] = [];
  for (const file of topic.files) {
    const docPath = path.join(projectDir, file);
    if (fs.existsSync(docPath)) documents.push(fs.readFileSync(docPath, 'utf8'));
  }
  return contradictoryKeys(documents);
}

/**
 * Snapshot the on-disk text of every document named.
 *
 * `required` is what the APPLY path passes, and it is a guardrail rather than
 * bookkeeping: the gutting floor and the voice lint only run over documents that
 * are in this snapshot, so a finding whose `LOCATION` does not resolve would
 * otherwise be applied with no floor under it at all. The native round reads the
 * same file with `read_to_string(…)?` and fails, so this fails too.
 *
 * A bundle's own file list is NOT required — a pack may legitimately name a
 * primer document that lives outside the project directory.
 */
function snapshotDocuments(
  projectDir: string,
  files: Iterable<string>,
  required = false,
): Map<string, string> {
  const snapshot = new Map<string, string>();
  for (const file of files) {
    const docPath = path.join(projectDir, file);
    if (fs.existsSync(docPath)) {
      snapshot.set(file, fs.readFileSync(docPath, 'utf8'));
    } else if (required) {
      throw new Error(
        `an accepted finding names ${file}, which does not exist under ${projectDir} — ` +
          'refusing to apply a round whose edits the gutting floor and the voice lint ' +
          'could not be held against',
      );
    }
  }
  return snapshot;
}

/**
 * Dispatch one reviewer, re-asking once if it reviewed a different subsystem.
 *
 * The reviewer's provider is pinned per reviewer and the chat is incognito, so
 * two lenses are two independent perspectives rather than one conversation
 * asked twice.
 */
async function dispatchReview(
  ctx: CampaignContext,
  reviewer: Reviewer,
  bundlePath: string,
  topic: BundleTopic,
  roundDir: string,
): Promise<string> {
  const prompt = renderWorkflowTemplate('spec-refinement/external-design-review.md', {
    REVIEWER_PERSONA: reviewer.persona,
    BUNDLE_PATH: bundlePath,
    DOMAIN_FRAMING: domainFraming(ctx.domain, 'review'),
    GUIDANCE: guidanceSection(ctx.guidance),
  });

  for (let attempt = 1; attempt <= MAX_REVIEW_ATTEMPTS; attempt++) {
    const result = await askOne(prompt, `the ${reviewer.key} review of ${topic.bundleName}`, {
      ...ctx.ask,
      include: [reviewer.provider],
      incognito: true,
    });
    const content = result.content ?? '';
    const suffix = attempt === 1 ? '' : `.attempt-${attempt}`;
    fs.writeFileSync(
      path.join(roundDir, `review-${reviewerSlug(reviewer.key)}${suffix}.md`),
      content,
    );
    if (reviewIsOnTopic(content, topic)) return content;
    fs.writeFileSync(
      path.join(roundDir, `review-${reviewerSlug(reviewer.key)}${suffix}.rejected.md`),
      content,
    );
    console.warn(`  !! ${reviewer.key} reviewed a different subsystem; re-asking`);
  }

  throw new Error(
    `reviewer ${reviewer.key} produced off-topic output for bundle ${topic.bundleName} ` +
      `${MAX_REVIEW_ATTEMPTS} times`,
  );
}

/**
 * The shape a triage answer must have.
 *
 * Declaring it is what turns "the reviewer found nothing" and "nobody could
 * read the reviewer" into two different, distinguishable facts. Before the
 * shape existed both arrived as an empty finding list, and the empty list
 * ADVANCES the convergence gate — so an unreadable verdict was a vote for
 * "done". A `findings: []` here is a positive statement by a model that
 * answered in shape; anything the server could not validate never reaches the
 * count at all.
 *
 * `status` is kept as a field rather than split into two lists because the
 * distinction the un-primed triage draws — accepted vs already-present — is the
 * judgement being asked for, and a shape that could not express
 * `ALREADY_PRESENT` would quietly re-run the priming the pass exists to avoid.
 */
export const TRIAGE_SCHEMA = {
  type: 'object',
  required: ['findings'],
  properties: {
    findings: {
      type: 'array',
      items: {
        type: 'object',
        required: ['status', 'severity', 'location', 'section', 'summary', 'instruction'],
        properties: {
          status: { enum: ['ACCEPT', 'ALREADY_PRESENT'] },
          severity: { enum: ['critical', 'high', 'medium', 'low'] },
          location: { type: 'string', minLength: 1 },
          section: { type: 'string', minLength: 1 },
          summary: { type: 'string', minLength: 1 },
          instruction: { type: 'string' },
        },
      },
    },
  },
} as const;

interface TriageDocument {
  findings: Array<{
    status: 'ACCEPT' | 'ALREADY_PRESENT';
    severity: TriagedFinding['severity'];
    location: string;
    section: string;
    summary: string;
    instruction: string;
  }>;
}

/**
 * One reviewer's triage, as a fact the round can act on.
 *
 * `read` with an empty `accepted` is a CLEAN reviewer. `unreadable` is not — and
 * the two must never collapse into one another, which is the whole reason this
 * is a discriminated union rather than a `TriagedFinding[]`.
 */
export type TriageOutcome =
  | { readonly kind: 'read'; readonly accepted: TriagedFinding[] }
  | { readonly kind: 'unreadable'; readonly reason: string };

/** Ask the un-primed triage to judge ONE reviewer's findings against the bundle. */
async function dispatchTriage(
  ctx: CampaignContext,
  reviewer: Reviewer,
  bundlePath: string,
  review: string,
  roundDir: string,
): Promise<TriageOutcome> {
  const prompt = renderWorkflowTemplate('spec-refinement/unprimed-triage.md', {
    BUNDLE_PATH: bundlePath,
    DOMAIN_FRAMING: domainFraming(ctx.domain, 'triage'),
    REVIEWS: review,
  });
  const outcome = await askStructured<TriageDocument>(
    prompt,
    `the triage of ${reviewer.key}'s findings`,
    TRIAGE_SCHEMA,
    {
      ...ctx.ask,
      include: [reviewer.provider],
      incognito: true,
    },
  );
  if (outcome.kind === 'unreadable') {
    fs.writeFileSync(
      path.join(roundDir, `triage-${reviewerSlug(reviewer.key)}.unreadable.txt`),
      outcome.reason,
    );
    return outcome;
  }
  fs.writeFileSync(
    path.join(roundDir, `triage-${reviewerSlug(reviewer.key)}.json`),
    JSON.stringify(outcome.value, null, 2),
  );
  return {
    kind: 'read',
    accepted: outcome.value.findings
      .filter(finding => finding.status === 'ACCEPT')
      .map(finding => ({
        location: finding.location,
        section: finding.section,
        summary: finding.summary,
        instruction: finding.instruction,
        severity: finding.severity,
      })),
  };
}

/**
 * The frame-challenge lens — gate signal 3.
 *
 * Dispatched to the ROSTER, not to whatever the server would select by default:
 * the native round asked the resolved reviewers, and an open frame challenge is
 * a gate signal, so which model produced it is part of the campaign's evidence
 * rather than an implementation detail. Leaving the selection unconstrained
 * would also be the one place `--include` was silently dropped without the
 * roster taking its job over.
 */
async function dispatchFrameChallenge(
  ctx: CampaignContext,
  reviewers: Reviewer[],
  bundlePath: string,
  roundDir: string,
): Promise<number> {
  const prompt = renderWorkflowTemplate('spec-refinement/frame-challenge.md', {
    BUNDLE_PATH: bundlePath,
  });
  const outcome = await askStructured<{ openChallenges: string[] }>(
    prompt,
    'the frame-challenge lens',
    FRAME_CHALLENGE_SCHEMA,
    {
      ...ctx.ask,
      include: Array.from(distinctProviders(reviewers)),
      incognito: true,
    },
  );
  if (outcome.kind === 'unreadable') {
    // An unreadable frame challenge is an OPEN challenge, not an empty one.
    //
    // Returning zero here is the same silent, directional failure as an
    // unreadable verdict counting as clean: `frameChallengeOpenCount === 0` is
    // one of the four conditions the convergence gate requires, so a JSON parse
    // error used to be a vote for "the frame survives scrutiny". The lens has to
    // SAY the frame survives; failing to speak is not saying it.
    fs.writeFileSync(path.join(roundDir, 'frame-challenge.unreadable.txt'), outcome.reason);
    console.warn(`  !! the frame-challenge lens was unreadable (${outcome.reason});`);
    console.warn('     counting it as an OPEN challenge rather than an empty one');
    return 1;
  }
  fs.writeFileSync(
    path.join(roundDir, 'frame-challenge.json'),
    JSON.stringify(outcome.value, null, 2),
  );
  return outcome.value.openChallenges.length;
}

/** The shape the frame-challenge lens answers in. */
export const FRAME_CHALLENGE_SCHEMA = {
  type: 'object',
  required: ['openChallenges'],
  properties: {
    openChallenges: { type: 'array', items: { type: 'string' } },
  },
} as const;

/**
 * Hold every document an editing step touched to the gutting floor and the
 * design-as-planned voice lint, repairing voice slips in a bounded loop.
 *
 * `repair` renders the repair prompt for one document; when it is absent the
 * lint is fatal on the first violation (the consolidation pass, which has no
 * repair step of its own).
 */
async function enforceEditGuardrails(
  ctx: CampaignContext,
  before: Map<string, string>,
  repair: ((documentPath: string, flagged: string) => Promise<void>) | undefined,
  roundLabel: string,
): Promise<string[]> {
  const touched: string[] = [];
  for (const [file, original] of before) {
    const docPath = path.join(ctx.projectDir, file);
    let updated = fs.existsSync(docPath) ? fs.readFileSync(docPath, 'utf8') : '';
    // The floor is defensive, not the primary protection — the primary
    // protection is that the step EDITS in place rather than re-emitting the
    // document. This catches the case where it re-emitted it anyway.
    assertNotGutted(docPath, original, updated);

    for (let pass = 0; pass <= MAX_VOICE_REPAIR_PASSES; pass++) {
      const violations = designVoiceViolations(original, updated);
      if (violations.length === 0) break;
      if (!repair) {
        lintDesignAsPlannedVoice(original, updated);
      }
      if (pass === MAX_VOICE_REPAIR_PASSES) {
        const first = violations[0]!;
        throw new Error(
          `design-as-planned voice violation persisted after ${MAX_VOICE_REPAIR_PASSES} ` +
            `repair pass(es) in ${roundLabel}: banned history marker ` +
            `${JSON.stringify(first.marker)} in added line ${JSON.stringify(first.line)}`,
        );
      }
      const flagged = violations
        .map(v => `- ${JSON.stringify(v.line)}  (history wording: ${JSON.stringify(v.marker)})`)
        .join('\n');
      await repair!(file, flagged);
      updated = fs.existsSync(docPath) ? fs.readFileSync(docPath, 'utf8') : '';
      // A repair pass edits in place too, so hold it to the same floor.
      assertNotGutted(docPath, original, updated);
    }

    if (updated !== original) touched.push(docPath);
  }
  return touched;
}

/** Commit a round's applied edits through the delivery-aware native seam. */
async function checkpoint(
  ctx: CampaignContext,
  message: string,
  touched: string[],
): Promise<string | undefined> {
  if (touched.length === 0) return undefined;
  const stdout = await runAh([
    'spec',
    'checkpoint',
    `--project-dir=${ctx.projectDir}`,
    `--message=${message}`,
    `--delivery=${ctx.delivery}`,
    ...touched,
  ]);
  const sha = stdout.trim().split('\n').pop()?.trim();
  return sha && sha.length > 0 ? sha : undefined;
}

export interface RoundOptions {
  bundleName: string;
  roundNumber: number;
  reviewers: Reviewer[];
  consolidate: boolean;
}

/** Run one full refinement round and return the signals it produced. */
export async function runRefinementRound(
  ctx: CampaignContext,
  options: RoundOptions,
): Promise<LedgerRound & { bundleFile: string }> {
  const { bundleName, roundNumber, reviewers } = options;
  const roundDir = path.join(ctx.workDir, bundleName, `round-${roundNumber}`);

  console.log(`Round ${roundNumber} for subsystem ${bundleName}`);

  // 1. Bundle — re-packed every round, so each review sees what the previous
  //    round's apply actually left on disk.
  const bundlePath = await bundleSubsystem(ctx, bundleName, roundDir);
  const bundleContent = fs.readFileSync(bundlePath, 'utf8');
  const topic = bundleTopic(bundleName, bundleContent);

  // Single-source-of-truth snapshot BEFORE this round mutates anything, so any
  // newly contradictory key can be attributed to this round and not to history.
  const contradictionsBefore = subsystemContradictoryKeys(ctx.projectDir, topic);

  // 2. Review — independent reviewers, each pinned to its own provider in its
  //    own incognito chat, plus the frame-challenge lens gate signal 3 reads.
  const reviewResults = await Promise.all(
    reviewers.map(async reviewer => ({
      reviewer,
      content: await dispatchReview(ctx, reviewer, bundlePath, topic, roundDir),
    })),
  );
  const frameChallengeOpenCount = await dispatchFrameChallenge(
    ctx,
    reviewers,
    bundlePath,
    roundDir,
  );

  // 3. Triage — un-primed dedup against the current spec, per reviewer, so a
  //    CLEAN reviewer is a reviewer whose own findings were all already covered.
  const findings: TriagedFinding[] = [];
  const cleanReviewers = new Set<string>();
  const readReviewers = new Set<string>();
  const unreadableReviewers = new Map<string, string>();
  for (const { reviewer, content } of reviewResults) {
    const outcome = await dispatchTriage(ctx, reviewer, bundlePath, content, roundDir);
    if (outcome.kind === 'unreadable') {
      // THE bug this milestone exists for. An unreadable verdict used to parse
      // to an empty finding list, which is indistinguishable from a clean
      // reviewer — and a clean reviewer advances the convergence gate. So the
      // one parse failure that mattered was the one that made a campaign
      // declare itself done. A reviewer nobody could read has certified
      // NOTHING: it is neither clean nor dirty, and it does not appear in the
      // reviewer set the gate counts.
      unreadableReviewers.set(reviewer.key, outcome.reason);
      console.warn(`  !! ${reviewer.key}: ${outcome.reason}`);
      console.warn(`     this reviewer does NOT count as a clean round`);
      continue;
    }
    readReviewers.add(reviewer.key);
    if (outcome.accepted.length === 0) cleanReviewers.add(reviewer.key);
    else findings.push(...outcome.accepted);
  }

  // Nothing to record at all: no finding, and no verdict anyone could read.
  // That is a broken round rather than a quiet one, and continuing would write
  // a ledger entry asserting a re-review that never happened.
  if (findings.length === 0 && readReviewers.size === 0) {
    const reasons = Array.from(unreadableReviewers)
      .map(([key, reason]) => `  - ${key}: ${reason}`)
      .join('\n');
    throw new Error(
      `refinement round for ${bundleName} produced no readable verdict from any reviewer:\n` +
        `${reasons}`,
    );
  }
  if (findings.length === 0 && cleanReviewers.size < MIN_INDEPENDENT_REVIEWERS) {
    if (unreadableReviewers.size === 0) {
      // The ROSTER is too small — nothing went wrong in this round, there were
      // simply never enough independent perspectives for a convergence claim.
      // That is a configuration error and it fails loudly and immediately, as
      // it always has: recording round after round of a campaign that can never
      // converge would burn a reviewer budget to reach the same verdict slowly.
      throw new Error(
        `refinement round for ${bundleName} is not convergence-eligible: need at least ` +
          `${MIN_INDEPENDENT_REVIEWERS} distinct reviewers, got ${cleanReviewers.size}`,
      );
    }
    // A reviewer WAS dispatched and could not be read. The round happened and
    // its signals are real; what it cannot do is certify convergence, and the
    // durable gate is where that refusal belongs — `convergenceSignals` counts
    // the read reviewers below and stalls the subsystem. Throwing here would
    // leave the campaign with no evidence of the round that failed, and an
    // operator with nothing to read but a stack trace.
    console.warn(
      `  !! ${bundleName} round ${roundNumber} is not convergence-eligible: ` +
        `${cleanReviewers.size} clean reviewer(s), ${unreadableReviewers.size} unreadable, ` +
        `need ${MIN_INDEPENDENT_REVIEWERS}`,
    );
  }

  // 4. Apply — an in-place editing session, then the guardrails.
  let checkpointCommit: string | undefined;
  if (findings.length > 0) {
    const findingsPath = path.join(roundDir, 'accepted-findings.md');
    fs.writeFileSync(findingsPath, renderFindings(findings));
    const before = snapshotDocuments(
      ctx.projectDir,
      new Set(findings.map(finding => finding.location)),
      true,
    );

    await runSession(`apply ${findings.length} finding(s) to ${bundleName}`, {
      ...sessionAgentOf(ctx),
      role: 'implementation',
      prompt: renderWorkflowTemplate('spec-refinement/apply-findings.md', {
        FINDINGS_PATH: findingsPath,
        GUIDANCE: guidanceSection(ctx.guidance),
      }),
      metadata: { subsystem: bundleName, phase: 'apply', round: roundNumber },
    });

    const touched = await enforceEditGuardrails(
      ctx,
      before,
      async (file, flagged) => {
        await runSession(`repair design voice in ${file}`, {
          ...sessionAgentOf(ctx),
          role: 'implementation',
          prompt: renderWorkflowTemplate('spec-refinement/voice-repair.md', {
            DOCUMENT_PATH: file,
            FLAGGED_LINES: flagged,
          }),
          metadata: { subsystem: bundleName, phase: 'voice-repair', round: roundNumber },
        });
      },
      `${bundleName} round ${roundNumber}`,
    );
    checkpointCommit = await checkpoint(
      ctx,
      `${ctx.domain}(refine): checkpoint round ${roundNumber} for ${bundleName}`,
      touched,
    );
  } else {
    console.log('  -> no genuinely-new findings; nothing to apply');
  }

  // 5. Consolidate — every N rounds and before any convergence claim.
  let consolidationPasses = 0;
  if (options.consolidate) {
    await runConsolidationPass(ctx, bundleName, bundlePath, topic, roundDir);
    consolidationPasses = 1;
  }

  const contradictionsAfter = subsystemContradictoryKeys(ctx.projectDir, topic);

  return {
    bundleFile: bundlePath,
    roundNumber,
    // The reviewers whose verdicts were actually READ — not every reviewer that
    // was dispatched. `convergenceSignals` counts this field as the round's
    // independent reviewers, so a reviewer whose answer nobody could parse must
    // not appear in it: it would be counted as having certified a bundle it
    // never spoke about.
    reviewers: reviewers.map(reviewer => reviewer.key).filter(key => readReviewers.has(key)),
    newMustFixCount: findings.length,
    contradictionsIntroduced: newlyIntroducedContradictions(
      contradictionsBefore,
      contradictionsAfter,
    ),
    frameChallengeOpenCount,
    roundsSinceNewMustFix: 0, // re-derived by the ledger writer
    consolidationPasses,
    convergenceVerdict: 'pending',
    ...(checkpointCommit ? { checkpointCommit } : {}),
  };
}

/** The accepted findings, as the apply step's input document. */
function renderFindings(findings: TriagedFinding[]): string {
  return findings
    .map(finding =>
      [
        `- STATUS: ACCEPT`,
        `  SEVERITY: ${finding.severity}`,
        `  LOCATION: ${finding.location}`,
        `  SECTION: ${finding.section}`,
        `  SUMMARY: ${finding.summary}`,
        `  INSTRUCTION: ${finding.instruction}`,
      ].join('\n'),
    )
    .join('\n');
}

/**
 * One consolidation pass over a subsystem: collapse redundancy, establish a
 * single source of truth, resolve contradictions.
 *
 * The voice lint is FATAL here rather than repaired: consolidation rewrites
 * prose wholesale, so a history-voice slip is a symptom of the pass narrating
 * its own edits, not a stray line worth repairing.
 */
export async function runConsolidationPass(
  ctx: CampaignContext,
  bundleName: string,
  bundlePath: string,
  topic: BundleTopic,
  roundDir: string,
): Promise<{ contradictionsIntroduced: number; checkpointCommit?: string; notes: string[] }> {
  const before = snapshotDocuments(ctx.projectDir, topic.files);
  const contradictionsBefore = subsystemContradictoryKeys(ctx.projectDir, topic);
  const reportPath = path.posix.join(roundDir.split(path.sep).join('/'), 'consolidation.json');

  const result = await runSession(`consolidate ${bundleName}`, {
    ...sessionAgentOf(ctx),
    role: 'implementation',
    prompt: renderWorkflowTemplate('spec-refinement/consolidation.md', {
      SUBSYSTEM: bundleName,
      BUNDLE_PATH: bundlePath,
      OUTPUT_PATH: reportPath,
    }),
    metadata: { projectName: ctx.projectName, subsystem: bundleName, phase: 'consolidate' },
  });
  void result;

  const touched = await enforceEditGuardrails(
    ctx,
    before,
    undefined,
    `the ${bundleName} consolidation pass`,
  );
  const checkpointCommit = await checkpoint(
    ctx,
    `${ctx.domain}(consolidate): collapse redundancy for ${bundleName}`,
    touched,
  );

  let reported = 0;
  const notes: string[] = [];
  const reportFile = path.join(roundDir, 'consolidation.json');
  if (fs.existsSync(reportFile)) {
    try {
      const report = JSON.parse(fs.readFileSync(reportFile, 'utf8')) as {
        contradictionsIntroduced?: number;
        notes?: string[];
      };
      reported = Number(report.contradictionsIntroduced ?? 0);
      notes.push(...(report.notes ?? []));
    } catch {
      console.warn(`  !! ${bundleName}: consolidation report was not valid JSON`);
    }
  }

  // The mechanical reading wins over the self-report: a pass that says it
  // introduced nothing while leaving a key assigned two values still did.
  const measured = newlyIntroducedContradictions(
    contradictionsBefore,
    subsystemContradictoryKeys(ctx.projectDir, topic),
  );
  return {
    contradictionsIntroduced: Math.max(measured, reported),
    ...(checkpointCommit ? { checkpointCommit } : {}),
    notes,
  };
}

/**
 * Record a completed round in the DURABLE ledger and read the gate's verdict
 * back from it.
 *
 * The ledger is authoritative on purpose: the round's `rounds_since_new_must_fix`
 * streak, its `:convergence_verdict:` and the subsystem's status are all
 * re-derived by the native writer from the four-signal gate, so no loop — and no
 * Manager inside one — can record a convergence the ledger does not support.
 * The campaign scratchpad and the audit entry are written afterwards and are
 * best-effort: losing them costs visibility, not correctness.
 */
export async function recordRound(
  ctx: CampaignContext,
  bundleName: string,
  round: LedgerRound & { bundleFile: string },
): Promise<LedgerSubsystem> {
  const args = [
    'spec',
    'record-round',
    `--ledger=${ctx.ledgerPath}`,
    `--bundle=${bundleName}`,
    `--bundle-file=${round.bundleFile}`,
    `--reviewers=${round.reviewers.join(',')}`,
    `--new-must-fix=${round.newMustFixCount}`,
    `--contradictions-introduced=${round.contradictionsIntroduced}`,
    `--frame-challenges=${round.frameChallengeOpenCount}`,
    `--consolidation-passes=${round.consolidationPasses}`,
  ];
  if (round.checkpointCommit) args.push(`--checkpoint-commit=${round.checkpointCommit}`);
  await runAh(args);

  const subsystem = readSubsystem(ctx.ledgerPath, bundleName);
  if (!subsystem) {
    throw new Error(
      `\`ah spec record-round\` did not leave a ${bundleName} subsystem in ${ctx.ledgerPath}`,
    );
  }
  round.roundsSinceNewMustFix = subsystem.rounds.at(-1)?.roundsSinceNewMustFix ?? 0;
  round.convergenceVerdict = subsystemHasConverged(subsystem) ? 'converged' : 'pending';

  try {
    await sdk.appendMilestoneEntry({
      type: round.convergenceVerdict === 'converged' ? 'milestone_completed' : 'manager_note',
      milestoneId: subsystem.milestoneId,
      payload: { ...round, signals: convergenceSignals(subsystem) },
    });
  } catch (err) {
    console.warn(`  !! could not append the campaign audit entry: ${(err as Error).message}`);
  }

  return subsystem;
}

/** Read one subsystem's recorded history straight from the durable ledger. */
export function readSubsystem(ledgerPath: string, bundleName: string): LedgerSubsystem | undefined {
  if (!fs.existsSync(ledgerPath)) return undefined;
  return parseRefinementLedger(fs.readFileSync(ledgerPath, 'utf8')).subsystems.find(
    subsystem => subsystem.bundleName === bundleName,
  );
}

/**
 * The subsystems a campaign should work on.
 *
 * `--bundles` when given, otherwise every unit the project's bundle
 * configuration resolves to — minus the ones the durable ledger already
 * records as converged. Deriving the candidate set from the bundles rather than
 * from the ledger is what lets a FIRST round happen: a freshly bootstrapped
 * ledger has no subsystem milestones yet, and a campaign that read only the
 * ledger would decide it had nothing to do.
 */
export async function selectSubsystems(
  ctx: CampaignContext,
  explicit: string[],
  bundleGlob?: string,
): Promise<string[]> {
  const names =
    explicit.length > 0
      ? explicit
      : await resolveBundles(ctx, bundleGlob, path.join(ctx.workDir, 'bundles'));

  const converged = new Set<string>();
  if (fs.existsSync(ctx.ledgerPath)) {
    for (const subsystem of parseRefinementLedger(fs.readFileSync(ctx.ledgerPath, 'utf8'))
      .subsystems) {
      if (subsystemHasConverged(subsystem)) converged.add(subsystem.bundleName);
    }
  }
  return names.filter(name => !converged.has(name));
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
