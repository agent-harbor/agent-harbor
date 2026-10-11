/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * Speculative research that explores every possible answer and prunes on
 * reply.
 *
 * Waiting for a human is dead time only if nothing else is running. While a
 * feedback request is pending, research continues on every branch the answer
 * might open, and the arriving answer prunes the tree rather than starting it
 * (`specs/Design-First-Product-Development.md` § "Speculative research, pruned
 * by answers"). This module is the one place that decides how:
 *
 *   1. **Record the speculation.** The request carries the set of candidate
 *      answers being explored and the session exploring each
 *      (`FeedbackExploration`, written with `sdk.feedback.explore`). It is
 *      written before the first branch launches and after every change, so the
 *      speculation is a fact a reader can GET — not something implicit in
 *      which sessions happen to be running, which is unreadable the moment one
 *      of them exits.
 *   2. **Bound it.** Branches are cheap, not free: each holds a workspace of
 *      its own until it is pruned or kept. At most `maxConcurrent` candidate
 *      answers hold a branch at once; the excess is `queued` and launched only
 *      if the answer keeps it.
 *   3. **Prune on the answer.** Every session exploring an excluded answer is
 *      CANCELLED through the daemon (`sdk.cancelSession`), which stops its
 *      agent and releases its workspace. Pruning is not a note on a catalog:
 *      research that continues down an excluded direction is the waste this
 *      exists to remove. A queued excluded answer is never launched.
 *   4. **Re-aim what survives.** A kept direction's research is driven on
 *      with a narrowed brief that names what the user chose and what they
 *      ruled out, so the answer buys something for the branches that remain
 *      rather than only deleting the others. A speculative session is one
 *      agent turn, so the narrowed brief is the next turn of the same work: a
 *      continuation of the kept session (`continuesFrom`) that runs in the
 *      workspace the kept session holds (`workingCopy: 'inherit'`) once that
 *      session's turn has ended, finding every file it wrote. A kept answer
 *      that was still queued starts on the narrowed brief directly.
 *
 * The loop waits for the ANSWER, not for the branches: the speculative
 * sessions are spawned and left to work, and the request is polled until it
 * is answered, withdrawn or expires. That is also why no SSE stream is held
 * open per branch — a loop that waits on a human for hours must not hold a
 * socket per speculative session to do it.
 *
 * Everything here talks to the daemon through `@agent-harbor/sdk` only, which
 * is the seam `ah-lib/tests/speculative-research.test.ts` scripts; the
 * end-to-end proof that the daemon really ends the sessions and releases the
 * workspaces is `tests/e2e-tests/loop-modes/tests/speculative_research.rs`.
 */

import {
  sdk,
  type ExploredAnswer,
  type FeedbackExploration,
  type SpawnSessionRequest,
} from '@agent-harbor/sdk';
import { spawnSession } from './utils.js';

/** The bound when the caller names none. */
export const DEFAULT_MAX_SPECULATIVE_SESSIONS = 4;

/** Mirrors `MAX_SPECULATIVE_SESSIONS` in `crates/ah-rest-api-contract`. */
export const MAX_SPECULATIVE_SESSIONS = 64;

/** How often the pending request is read while the user thinks. */
export const DEFAULT_ANSWER_POLL_MS = 2_000;

/** One direction the answer might open: a candidate answer of the request. */
export interface Direction {
  /** The option id of the request that this direction answers. */
  readonly answer: string;
  /** What the option says, for prompts and logs. */
  readonly label: string;
}

/** What the answer decided, as the re-aim prompt is told it. */
export interface AnswerDecision {
  /** The directions the response selected. */
  readonly kept: readonly Direction[];
  /** The directions the response ruled out. */
  readonly excluded: readonly Direction[];
  /** The comment the user sent with the answer, if any. */
  readonly comment?: string;
}

/** Everything one speculation needs. */
export interface SpeculationPlan {
  /** The pending `options` request whose answers are explored. */
  readonly feedbackId: string;
  /** The candidate answers to explore, in the order they are taken up. */
  readonly directions: readonly Direction[];
  /** At most this many candidate answers hold a branch at once. */
  readonly maxConcurrent: number;
  /**
   * The session request every branch is spawned from: role, agent, working
   * copy, metadata. The prompt is per direction.
   */
  readonly spawn: Omit<SpawnSessionRequest, 'prompt'>;
  /** The brief a branch exploring `direction` starts with. */
  readonly explorePrompt: (direction: Direction) => string;
  /** The narrowed brief a branch the answer kept is driven with. */
  readonly reaimPrompt: (direction: Direction, decision: AnswerDecision) => string;
  /** Poll interval while waiting for the answer. */
  readonly pollMs?: number;
}

/** One kept direction and what re-aiming it did. */
export interface KeptBranch {
  readonly direction: Direction;
  /** The session that explored the direction (or, if it was queued, the one that started it). */
  readonly sessionId: string;
  /**
   * `continued`: the narrowed brief runs as `continuationId`, in the explorer's
   * workspace. `launched`: the direction was still queued and its first
   * session started on the narrowed brief.
   */
  readonly reaim:
    | { readonly kind: 'continued'; readonly continuationId: string }
    | { readonly kind: 'launched' };
}

/** What the speculation ended with. */
export interface SpeculationOutcome {
  /** How the request ended. */
  readonly status: 'answered' | 'withdrawn' | 'expired';
  readonly kept: readonly KeptBranch[];
  readonly pruned: readonly { readonly direction: Direction; readonly sessionId?: string }[];
  /** The record as last written to the request. */
  readonly exploration: FeedbackExploration;
}

/** A plan that cannot be speculated on, refused before anything launches. */
export class SpeculationPlanError extends Error {
  override readonly name = 'SpeculationPlanError';
}

/** A kept branch whose narrowed brief could not be started. */
export class ReaimRefusedError extends Error {
  override readonly name = 'ReaimRefusedError';
}

/** Statuses after which a session's turn is over and its workspace may be continued. */
const TURN_ENDED = new Set([
  'completed',
  'succeeded',
  'done',
  'finished',
  'reclaimed',
  'failed',
  'error',
  'stopped',
  'cancelled',
  'canceled',
  'timed_out',
]);

/** How long a continuation keeps being retried while the daemon finishes reaping its predecessor. */
export const CONTINUATION_REAP_TIMEOUT_MS = 120_000;

/**
 * Spawn a continuation, retrying while the daemon still counts its predecessor
 * as running.
 *
 * The session resource can report a turn as ended (its terminal status frame
 * arrived) before the executor has reaped the process and written the row the
 * server judges `inherit` against — the same frame-before-row gap
 * `waitForSession` in `./utils.ts` documents. The server refuses the
 * continuation with `409` in that window, which is right (the agent may still
 * be writing), so the refusal is retried until the row catches up, and anything
 * else is raised at once.
 */
async function spawnContinuation<T>(
  predecessor: string,
  spawn: () => Promise<T>,
  pollMs: number,
): Promise<T> {
  const deadline = Date.now() + CONTINUATION_REAP_TIMEOUT_MS;
  for (;;) {
    try {
      return await spawn();
    } catch (error) {
      const conflict = (error as { status?: unknown } | null)?.status === 409;
      if (!conflict || Date.now() >= deadline) throw error;
      console.log(`  waiting for ${predecessor} to be reaped before continuing it`);
      await new Promise(resolve => setTimeout(resolve, Math.max(pollMs, 50)));
    }
  }
}

/** Poll a session until its turn has ended. */
async function waitForTurnEnd(sessionId: string, pollMs: number): Promise<void> {
  for (;;) {
    const session = await sdk.readSession(sessionId);
    if (TURN_ENDED.has(session.status?.toLowerCase() ?? '')) return;
    await new Promise(resolve => setTimeout(resolve, pollMs));
  }
}

/**
 * Check a plan before launching anything.
 *
 * The bound must be a whole number between 1 and the server's ceiling, and the
 * directions distinct and non-empty. Refusing here rather than at the first
 * `explore` write means a plan the server would reject never launches a
 * session it then cannot record.
 */
export function validateSpeculationPlan(plan: SpeculationPlan): void {
  if (
    !Number.isInteger(plan.maxConcurrent) ||
    plan.maxConcurrent < 1 ||
    plan.maxConcurrent > MAX_SPECULATIVE_SESSIONS
  ) {
    throw new SpeculationPlanError(
      `the speculation bound must be a whole number between 1 and ${MAX_SPECULATIVE_SESSIONS}, ` +
        `got ${plan.maxConcurrent}`,
    );
  }
  if (plan.directions.length === 0) {
    throw new SpeculationPlanError('a speculation needs at least one candidate answer');
  }
  const seen = new Set<string>();
  for (const direction of plan.directions) {
    if (direction.answer.trim() === '') {
      throw new SpeculationPlanError('a candidate answer id cannot be empty');
    }
    if (seen.has(direction.answer)) {
      throw new SpeculationPlanError(`candidate answer '${direction.answer}' is listed twice`);
    }
    seen.add(direction.answer);
  }
}

/**
 * Split the directions by what an `options` response selected.
 *
 * A response without `selectedOptions` is refused rather than read as "nothing
 * selected": reading it that way would prune every direction, including the
 * one the user chose.
 */
export function decideOnAnswer(
  directions: readonly Direction[],
  response: unknown,
  comment?: string,
): AnswerDecision {
  const selected = (response as { selectedOptions?: unknown } | null | undefined)?.selectedOptions;
  if (!Array.isArray(selected) || !selected.every(id => typeof id === 'string')) {
    throw new Error(
      'the answer carries no selectedOptions; a speculation explores an options request and ' +
        'reads which candidate answers the user selected',
    );
  }
  const chosen = new Set(selected as string[]);
  return {
    kept: directions.filter(direction => chosen.has(direction.answer)),
    excluded: directions.filter(direction => !chosen.has(direction.answer)),
    ...(comment ? { comment } : {}),
  };
}

/** The request as `sdk.feedback.get` returns it, narrowed to what is read here. */
export interface SettledRequest {
  status?: string;
  response?: unknown;
  comment?: string;
}

const SETTLED = new Set(['answered', 'withdrawn', 'expired']);

/**
 * Poll a feedback request until it is no longer pending.
 *
 * Polling rather than an event stream, deliberately: the wait is on a human and
 * may last hours, and a held stream per request is a socket per request for
 * the whole of it. The returned status is lower-cased.
 */
export async function waitForFeedbackSettled(
  feedbackId: string,
  pollMs: number = DEFAULT_ANSWER_POLL_MS,
): Promise<SettledRequest> {
  for (;;) {
    const request = (await sdk.feedback.get(feedbackId)) as SettledRequest;
    const status = request.status?.toLowerCase();
    if (status && SETTLED.has(status)) return { ...request, status };
    await new Promise(resolve => setTimeout(resolve, pollMs));
  }
}

/** Cancel a branch, treating a session the daemon no longer has as already gone. */
async function cancelBranch(sessionId: string): Promise<void> {
  try {
    await sdk.cancelSession(sessionId);
  } catch (error) {
    // Read the status structurally rather than with `instanceof SdkError`: the
    // error crosses a module boundary that a bundler or a test double may have
    // duplicated, and "the daemon no longer has this session" is the same
    // answer whichever copy of the class raised it.
    if ((error as { status?: unknown } | null)?.status === 404) return;
    throw error;
  }
}

/**
 * Explore every candidate answer of a pending request until the answer
 * arrives, then prune the excluded branches and re-aim the kept ones.
 *
 * See the module documentation for the four steps. Throws — after recording
 * the pruning and every re-aim that did start — when a kept branch's narrowed
 * brief cannot be started, because a survivor left on its original brief is
 * exactly the outcome this exists to prevent.
 */
export async function speculate(plan: SpeculationPlan): Promise<SpeculationOutcome> {
  validateSpeculationPlan(plan);
  const pollMs = plan.pollMs ?? DEFAULT_ANSWER_POLL_MS;

  // The record, in direction order. It is the loop's own working state AND
  // what is published, so the two cannot drift apart.
  const branches: ExploredAnswer[] = plan.directions.map(direction => ({
    answer: direction.answer,
    state: 'queued',
  }));
  const record = (): FeedbackExploration => ({
    maxConcurrent: plan.maxConcurrent,
    // Copies, so a later mutation of `branches` cannot reach a record already
    // handed to the SDK (or to a test double that kept it).
    answers: branches.map(branch => ({ ...branch })),
  });
  const publish = async (): Promise<FeedbackExploration> => {
    const exploration = record();
    await sdk.feedback.explore(plan.feedbackId, exploration);
    return exploration;
  };

  const metadataFor = (direction: Direction, extra: Record<string, unknown> = {}) => ({
    ...((plan.spawn.metadata as Record<string, unknown> | undefined) ?? {}),
    phase: 'speculate',
    feedbackId: plan.feedbackId,
    answer: direction.answer,
    ...extra,
  });
  const launch = async (
    index: number,
    prompt: string,
    state: 'exploring' | 'kept',
  ): Promise<string> => {
    const direction = plan.directions[index];
    const session = await spawnSession(`speculate ${direction.label}`, {
      ...plan.spawn,
      prompt,
      metadata: metadataFor(direction),
    });
    branches[index] = { answer: direction.answer, sessionId: session.id, state };
    return session.id;
  };

  // Steps 1 and 2: record, then launch up to the bound. The record is
  // published after EVERY launch rather than once at the end, so a run that
  // dies halfway still leaves a record naming each session it started.
  await publish();
  const initial = Math.min(plan.maxConcurrent, plan.directions.length);
  console.log(
    `Speculating on ${plan.directions.length} answer(s), ${initial} at once` +
      (plan.directions.length > initial ? `; ${plan.directions.length - initial} queued` : ''),
  );
  for (let index = 0; index < initial; index++) {
    await launch(index, plan.explorePrompt(plan.directions[index]), 'exploring');
    await publish();
  }

  // While the user thinks, the branches work. The loop waits for the answer.
  const settled = await waitForFeedbackSettled(plan.feedbackId, pollMs);
  const status = settled.status as SpeculationOutcome['status'];

  const decision: AnswerDecision =
    status === 'answered'
      ? decideOnAnswer(plan.directions, settled.response, settled.comment)
      : { kept: [], excluded: [...plan.directions] };
  const keptAnswers = new Set(decision.kept.map(direction => direction.answer));
  console.log(
    status === 'answered'
      ? `Answered: keeping ${decision.kept.map(d => d.label).join(', ') || 'none'}; pruning ` +
          `${decision.excluded.map(d => d.label).join(', ') || 'none'}`
      : `The request was ${status}; pruning every branch`,
  );

  // Step 3: prune first, so the resources an excluded branch holds are
  // released before anything new is started. Every cancellation is attempted
  // even if one fails, and a failed one is NOT recorded as pruned: a branch
  // the daemon could not cancel still holds its workspace, and the record
  // must not claim otherwise.
  const pruned: { direction: Direction; sessionId?: string }[] = [];
  const failures: string[] = [];
  for (let index = 0; index < plan.directions.length; index++) {
    const direction = plan.directions[index];
    if (keptAnswers.has(direction.answer)) continue;
    const sessionId = branches[index].sessionId;
    if (sessionId !== undefined) {
      try {
        await cancelBranch(sessionId);
      } catch (error) {
        failures.push(`${direction.label} (${sessionId}): ${String(error)}`);
        continue;
      }
      console.log(`  pruned ${direction.label}: cancelled ${sessionId}`);
    } else {
      console.log(`  pruned ${direction.label}: never launched`);
    }
    branches[index] = { ...branches[index], state: 'pruned' };
    pruned.push({ direction, ...(sessionId !== undefined ? { sessionId } : {}) });
  }
  if (failures.length > 0) {
    // Nothing is published: an answered request accepts only a settled record
    // (every answer kept or pruned), and claiming a branch pruned while its
    // session still holds a workspace would be the lie the record exists to
    // prevent. The stored record still names every session, so the operator
    // can see which ones to cancel.
    throw new Error(
      `could not cancel ${failures.length} excluded branch(es); their workspaces are still held:\n  ` +
        failures.join('\n  '),
    );
  }

  // Step 4: re-aim what survives. A kept explorer is one agent turn; once it
  // has ended, the narrowed brief continues it in the workspace it holds.
  const kept: KeptBranch[] = [];
  const refused: string[] = [];
  for (let index = 0; index < plan.directions.length; index++) {
    const direction = plan.directions[index];
    if (!keptAnswers.has(direction.answer)) continue;
    const narrowed = plan.reaimPrompt(direction, decision);
    const existing = branches[index].sessionId;
    if (existing === undefined) {
      const sessionId = await launch(index, narrowed, 'kept');
      kept.push({ direction, sessionId, reaim: { kind: 'launched' } });
      continue;
    }
    branches[index] = { ...branches[index], state: 'kept' };
    try {
      await waitForTurnEnd(existing, pollMs);
      const continuation = await spawnContinuation(
        existing,
        () =>
          spawnSession(`re-aim ${direction.label}`, {
            ...plan.spawn,
            prompt: narrowed,
            continuesFrom: existing,
            workingCopy: 'inherit',
            metadata: metadataFor(direction, { reaimed: true }),
          }),
        pollMs,
      );
      branches[index] = { ...branches[index], continuationId: continuation.id };
      kept.push({
        direction,
        sessionId: existing,
        reaim: { kind: 'continued', continuationId: continuation.id },
      });
      console.log(`  re-aimed ${direction.label}: ${continuation.id} continues ${existing}`);
    } catch (error) {
      refused.push(`${direction.label} (${existing}): ${String(error)}`);
    }
  }

  const exploration = await publish();
  if (refused.length > 0) {
    throw new ReaimRefusedError(
      `the answer kept ${refused.length} branch(es) whose narrowed brief could not be started, ` +
        `so their research stopped on its original brief:\n  ${refused.join('\n  ')}`,
    );
  }
  return { status, kept, pruned, exploration };
}
