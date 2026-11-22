/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * What `ah implement --graph` reports while the shipped graph runs.
 *
 * The run is durable and runs on the server: the adapter that started it only
 * FOLLOWS it, reading the run's node instances and turning what they did into
 * the campaign log the script loop prints (`== M1: …`, `  -> implement …`,
 * `  supervisor: COMPLETE`, the gate's transcript). Every line is derived from
 * an instance's recorded input, result and frames, never from a guess about
 * what probably happened, and each is emitted once however often the run is
 * read.
 *
 * The milestone log entries are NOT the follower's: the run's own steps record
 * them, in sequence (`implement-steps.ts`), so they land in the plan at the
 * point the script loop lands them — where the next agent reads them — rather
 * than whenever this process happens to poll, racing whatever edits the plan
 * then. The follower only reports a step's failure to record one, and asks
 * the adapter to announce a closed milestone to whoever launched the campaign
 * (`ah milestone announce`), which the gate cannot do from a script node's
 * empty environment.
 *
 * Pure: it consumes views and returns effects, so it is tested on recorded
 * views without a server.
 */

import type { NodeInstanceRecord, WorkflowRunView } from '@agent-harbor/sdk';
import {
  heartbeatEffectLines,
  heartbeatLine,
  reviewRoundLine,
  supervisorLine,
  unclosedMilestoneMessage,
  type HeartbeatDecision,
  type ReviewRoundSummary,
  type SupervisorDecision,
} from '../milestone-loop-core.js';

/** One thing the follower wants done, in order. */
export type FollowerEffect =
  | { kind: 'log'; line: string }
  | { kind: 'warn'; line: string }
  /** The gate closed this milestone: tell whoever launched the campaign. */
  | { kind: 'announce'; milestoneId: string };

/** What the follower needs to know about the campaign it reports on. */
export interface FollowerContext {
  maxIterations: number;
  /** Milestone id → name, for the `== M1: name` header. */
  names: Record<string, string>;
}

/** How a settled run ended, for the adapter to act on. */
export type RunOutcome =
  | { kind: 'succeeded' }
  | { kind: 'unclosed'; milestoneId: string; message: string }
  | { kind: 'failed'; message: string }
  | { kind: 'blocked'; message: string }
  | { kind: 'cancelled'; message: string };

function frameValue(node: NodeInstanceRecord, loopNode: string): string | number | undefined {
  for (const frame of node.frames ?? []) {
    if (frame.node !== loopNode) continue;
    return frame.loop === 'item' ? frame.key : frame.iteration;
  }
  return undefined;
}

function asRecord(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : {};
}

/**
 * Follows one run of a shipped implement graph.
 *
 * `observe` takes the latest view and returns the effects not yet emitted.
 */
export class RunFollower {
  private readonly emitted = new Set<string>();

  constructor(private readonly ctx: FollowerContext) {}

  private once(key: string, effects: FollowerEffect[], make: () => FollowerEffect[]): void {
    if (this.emitted.has(key)) return;
    this.emitted.add(key);
    effects.push(...make());
  }

  observe(view: WorkflowRunView): FollowerEffect[] {
    const effects: FollowerEffect[] = [];
    // Each instance's iteration count of the review round it belongs to, by
    // milestone/iteration, to print a round's header once.
    const reviewerCounts = new Map<string, number>();
    for (const node of view.nodes) {
      if (node.nodeId === 'prepare' && node.status === 'succeeded') {
        const reviewers = asRecord(node.result)['reviewers'];
        const milestone = String(frameValue(node, 'campaign'));
        const iteration = Number(frameValue(node, 'iterations'));
        if (Array.isArray(reviewers))
          reviewerCounts.set(`${milestone}/${iteration}`, reviewers.length);
      }
    }
    for (const node of view.nodes) this.observeNode(node, effects, reviewerCounts);
    return effects;
  }

  private observeNode(
    node: NodeInstanceRecord,
    effects: FollowerEffect[],
    reviewerCounts: Map<string, number>,
  ): void {
    const milestone = frameValue(node, 'campaign');
    if (milestone === undefined) return;
    const milestoneId = String(milestone);
    const iteration = Number(frameValue(node, 'iterations'));
    const started = node.status !== 'pending';
    const result = asRecord(node.result);
    const input = asRecord(node.input);
    const ctx = this.ctx;

    // A session phase: announced once its session exists, as the script loop
    // announces a spawn.
    const sessionLabel = ((): string | undefined => {
      switch (node.nodeId) {
        case 'implement':
          return `implement ${milestoneId} (iteration ${iteration})`;
        case 'audit':
          return `coordinate ${milestoneId}`;
        case 'supervise':
          return `supervise ${milestoneId}`;
        case 'heartbeat':
          return `heartbeat after ${milestoneId} iteration ${iteration}`;
        case 'reviewer': {
          const count = reviewerCounts.get(`${milestoneId}/${iteration}`) ?? 0;
          return `review ${milestoneId} (${String(input['reviewer'] ?? '?')}/${count})`;
        }
        default:
          return undefined;
      }
    })();
    if (sessionLabel !== undefined && node.sessionId) {
      if (node.nodeId === 'reviewer') {
        const round = Number(frameValue(node, 'review'));
        const count = reviewerCounts.get(`${milestoneId}/${iteration}`) ?? 0;
        this.once(`round:${milestoneId}/${iteration}/${round}`, effects, () => [
          {
            kind: 'log',
            line: `  review round ${round}: ${count} reviewer(s), 1 at a time, in place (in-place)`,
          },
        ]);
      }
      this.once(`session:${node.id}`, effects, () => [
        { kind: 'log', line: `  -> ${sessionLabel}` },
        { kind: 'log', line: `     session ${node.sessionId}` },
      ]);
    }

    switch (node.nodeId) {
      case 'start': {
        if (started) {
          this.once(`header:${milestoneId}`, effects, () => [
            { kind: 'log', line: `== ${milestoneId}: ${ctx.names[milestoneId] ?? ''}`.trimEnd() },
          ]);
        }
        if (node.status === 'succeeded') {
          this.once(`started:${milestoneId}`, effects, () =>
            [result['warning'], result['recordWarning']]
              .filter((warning): warning is string => typeof warning === 'string' && warning !== '')
              .map(warning => ({ kind: 'warn' as const, line: `  !! ${warning}` })),
          );
        }
        break;
      }
      case 'decide': {
        if (node.status !== 'succeeded') break;
        this.once(`decide:${node.id}`, effects, () => {
          const read = asRecord(result['read']) as unknown as SupervisorDecision;
          const out: FollowerEffect[] = [
            { kind: 'log', line: reviewRoundLine(result['summary'] as ReviewRoundSummary) },
            { kind: 'log', line: supervisorLine(read) },
          ];
          if (typeof result['recordWarning'] === 'string' && result['recordWarning']) {
            out.push({ kind: 'warn', line: `  !! ${result['recordWarning']}` });
          }
          if (result['exhausted'] === true) {
            out.push({
              kind: 'warn',
              line: '  !! supervisor asked for 3 review rounds without deciding; re-implementing',
            });
          }
          return out;
        });
        break;
      }
      case 'close': {
        if (node.status !== 'succeeded') break;
        this.once(`close:${node.id}`, effects, () => {
          const gate = asRecord(result['gate']);
          if (gate['ran'] !== true) return [];
          if (gate['passed'] !== true) {
            return [
              {
                kind: 'warn',
                line: `  !! \`ah review milestone\` refused: ${String(gate['refusal'])}`,
              },
            ];
          }
          const out: FollowerEffect[] = String(gate['report'] ?? '')
            .split('\n')
            .filter(line => line.trim())
            .map(line => ({ kind: 'log' as const, line: `  | ${line.trimEnd()}` }));
          out.push({ kind: 'announce', milestoneId });
          out.push({ kind: 'log', line: `  ${milestoneId} closed through the integrity gate.` });
          if (typeof result['recordWarning'] === 'string' && result['recordWarning']) {
            out.push({ kind: 'warn', line: `  !! ${result['recordWarning']}` });
          }
          return out;
        });
        break;
      }
      case 'advance': {
        if (node.status !== 'succeeded' || result['heartbeat'] !== true) break;
        this.once(`advance:${node.id}`, effects, () => {
          const decision = asRecord(result['decision']) as unknown as HeartbeatDecision;
          const out: FollowerEffect[] = [{ kind: 'log', line: heartbeatLine(decision) }];
          for (const line of heartbeatEffectLines({
            next: result['stop'] === true ? 'stop' : 'continue',
            state: {
              guidance: String(result['guidance']),
              reviewerCount: Number(result['reviewers']),
            },
            steered: result['steered'] === true,
            widened: result['widened'] === true,
          })) {
            out.push({ kind: 'log', line });
          }
          if (result['stop'] === true) {
            out.push({ kind: 'log', line: `  ${milestoneId} stopped while still open.` });
          }
          return out;
        });
        break;
      }
      default:
        break;
    }
  }

  /** How a settled run ended. */
  outcome(view: WorkflowRunView): RunOutcome {
    const run = view.run;
    switch (run.status) {
      case 'succeeded':
        return { kind: 'succeeded' };
      case 'failed': {
        // A milestone the gate did not close fails its `finish` step: the
        // campaign's own refusal, with the script loop's words.
        const finish = view.nodes.find(
          node => node.nodeId === 'finish' && node.status === 'failed',
        );
        if (finish) {
          const milestoneId = String(frameValue(finish, 'campaign'));
          return {
            kind: 'unclosed',
            milestoneId,
            message: unclosedMilestoneMessage(milestoneId, this.ctx.maxIterations),
          };
        }
        const failed = view.nodes.find(
          node => node.status === 'failed' && node.kind !== 'sequence' && node.error,
        );
        const why = failed?.error ? `${failed.path}: ${failed.error.detail}` : run.error?.detail;
        return { kind: 'failed', message: `the shipped graph failed${why ? ` (${why})` : ''}` };
      }
      case 'blocked':
        return {
          kind: 'blocked',
          message: `the shipped graph is blocked: ${(run.blockers ?? [])
            .map(blocker => `${blocker.nodeId ?? 'run'}: ${blocker.code}: ${blocker.detail}`)
            .join('; ')}`,
        };
      case 'cancelled':
        return { kind: 'cancelled', message: 'the shipped graph run was cancelled' };
      default:
        return { kind: 'failed', message: `the shipped graph run is still ${run.status}` };
    }
  }
}
