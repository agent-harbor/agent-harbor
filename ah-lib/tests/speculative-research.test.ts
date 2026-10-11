/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Speculative research: every candidate answer explored while the user thinks,
 * pruned on the reply (`specs/Design-First-Product-Development.md`
 * § "Speculative research, pruned by answers").
 *
 * ## What is real here and what is scripted
 *
 * Everything in `ah-lib` is real: the `ah exec speculate` loop as an operator
 * invokes it (argument parsing, the prompt templates under
 * `workflows/speculation/`), the speculation module it drives, and the spawn
 * helper that records parentage. The ONLY scripted component is the
 * `@agent-harbor/sdk` client — the HTTP seam, scripted for the same reason
 * `tests/fan-out-parentage.test.ts` scripts it: what these tests decide is what
 * the loop ASKS the daemon to do, and a daemon double is the one place that
 * can answer "which sessions did the loop cancel, and which does it still hold".
 *
 * The double models the facts pruning and re-aiming are about. A spawned
 * session HOLDS a workspace (every branch is spawned with a working copy of its
 * own) until it is cancelled — whether or not its agent's turn has ended,
 * because the daemon retains a completed session's workspace until a lifecycle
 * action releases it. A cancelled session's row is gone, as
 * `DELETE /sessions/{id}` makes it. A continuation spawned with
 * `workingCopy: 'inherit'` is refused while its predecessor's turn is still
 * running, and otherwise takes the workspace over, as the server does. And the
 * double refuses an exploration record the server would refuse (more branches
 * exploring than the bound), so a loop that broke the bound fails here rather
 * than only against a live server.
 *
 * The end-to-end half — that the real daemon ends the sessions and releases
 * the workspaces — is `tests/e2e-tests/loop-modes/tests/speculative_research.rs`.
 */

import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** One session as the double's daemon sees it. */
interface DaemonSession {
  id: string;
  prompt: string;
  request: Record<string, unknown>;
  /** The agent's turn is still running. */
  running: boolean;
  /** `readSession` calls until a running turn ends. */
  turnPolls: number;
  /** The session this one continues, if it was spawned as a continuation. */
  continuesFrom?: string;
  /** The session's own workspace has not been released. */
  holdsWorkspace: boolean;
}

interface Exploration {
  maxConcurrent: number;
  answers: Array<{ answer: string; sessionId?: string; state: string }>;
}

const daemon = {
  sessions: new Map<string, DaemonSession>(),
  /** Every spawn request, in order, including those of cancelled sessions. */
  spawns: [] as Array<Record<string, unknown>>,
  cancelled: [] as string[],
  explorations: [] as Exploration[],
  /** Most sessions holding a workspace at once BEFORE the answer arrived. */
  maxHeldBeforeAnswer: 0,
  answered: false,
  /** `feedback.get` calls left before the scripted answer is returned. */
  pendingReads: 0,
  answer: undefined as { response: unknown; comment?: string } | undefined,
  /** Whether a continuation into an inherited workspace is accepted. */
  acceptContinuations: true,
  /**
   * Continuations refused with 409 although the predecessor's turn has ended:
   * the daemon reports the turn over before the executor has reaped it.
   */
  unreapedRefusals: 0,
  /** Ends a branch's agent turn as soon as it is spawned (the daemon keeps its workspace). */
  finishTurnsImmediately: false,
  feedbackId: 'fb-1',
  /** Sessions minted so far, so each id is distinguishable and predictable. */
  minted: 0,
  options: [] as Array<{ id: string; label: string }>,
  question: '',
};

function held(): DaemonSession[] {
  return [...daemon.sessions.values()].filter(session => session.holdsWorkspace);
}

function resetDaemon(): void {
  daemon.sessions.clear();
  daemon.spawns.length = 0;
  daemon.cancelled.length = 0;
  daemon.explorations.length = 0;
  daemon.maxHeldBeforeAnswer = 0;
  daemon.answered = false;
  daemon.pendingReads = 3;
  daemon.answer = undefined;
  daemon.acceptContinuations = true;
  daemon.unreapedRefusals = 0;
  daemon.finishTurnsImmediately = false;
  daemon.options = [];
  daemon.question = '';
  daemon.minted = 0;
}

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    spawnSession: async (request: Record<string, unknown>) => {
      const predecessorId = request['continuesFrom'] as string | undefined;
      if (request['workingCopy'] === 'inherit') {
        const predecessor = predecessorId ? daemon.sessions.get(predecessorId) : undefined;
        if (!daemon.acceptContinuations || !predecessor) {
          throw Object.assign(new Error('continuation refused'), { status: 400 });
        }
        if (predecessor.running || daemon.unreapedRefusals-- > 0) {
          // The server's rule: two live agents never share a working tree.
          throw Object.assign(new Error(`${predecessorId} is still running`), { status: 409 });
        }
        // The hand-over: the continuation holds the workspace now.
        predecessor.holdsWorkspace = false;
      }
      daemon.spawns.push(request);
      daemon.minted += 1;
      const id = `ses-${daemon.minted}`;
      daemon.sessions.set(id, {
        id,
        prompt: String(request['prompt']),
        request,
        running: !daemon.finishTurnsImmediately,
        turnPolls: 2,
        holdsWorkspace: true,
        ...(predecessorId ? { continuesFrom: predecessorId } : {}),
      });
      if (!daemon.answered) {
        daemon.maxHeldBeforeAnswer = Math.max(daemon.maxHeldBeforeAnswer, held().length);
      }
      return { id, status: 'queued' };
    },
    cancelSession: async (sessionId: string) => {
      const session = daemon.sessions.get(sessionId);
      if (!session) throw Object.assign(new Error('not found'), { status: 404 });
      session.running = false;
      session.holdsWorkspace = false;
      daemon.cancelled.push(sessionId);
      // `DELETE /sessions/{id}` deletes the row.
      daemon.sessions.delete(sessionId);
    },
    readSession: async (sessionId: string) => {
      const session = daemon.sessions.get(sessionId);
      if (!session) throw Object.assign(new Error('not found'), { status: 404 });
      // A running turn ends after a couple of reads.
      if (session.running && --session.turnPolls <= 0) session.running = false;
      return { id: sessionId, status: session.running ? 'running' : 'completed' };
    },
    feedback: {
      queue: async (request: Record<string, unknown>) => {
        daemon.question = String(request['question']);
        daemon.options = request['options'] as Array<{ id: string; label: string }>;
        return { id: daemon.feedbackId, status: 'pending' };
      },
      get: async () => {
        const base = {
          id: daemon.feedbackId,
          type: 'options',
          question: daemon.question,
          options: daemon.options,
        };
        if (daemon.pendingReads > 0 || daemon.answer === undefined) {
          daemon.pendingReads -= 1;
          return { ...base, status: 'pending' };
        }
        daemon.answered = true;
        return {
          ...base,
          status: 'answered',
          response: daemon.answer.response,
          ...(daemon.answer.comment ? { comment: daemon.answer.comment } : {}),
        };
      },
      explore: async (_feedbackId: string, exploration: Exploration) => {
        // The server's bound rule, so a loop that broke it fails here too.
        const exploring = exploration.answers.filter(a => a.state === 'exploring').length;
        if (exploring > exploration.maxConcurrent) {
          throw Object.assign(new Error(`${exploring} exploring above the bound`), {
            status: 400,
          });
        }
        daemon.explorations.push(structuredClone(exploration));
        return { id: daemon.feedbackId, exploration };
      },
    },
  },
}));

const { executeLoop } = await import('../loops/rigid/speculate.js');
const { SpeculationPlanError, ReaimRefusedError, speculate } = await import(
  '../loops/speculative-research.js'
);

/** A unique log file per test, per `AGENTS.md` §"Test writing guidelines". */
function uniqueLog(testName: string): string {
  const directory = path.resolve(process.cwd(), 'target/test-logs/ah-lib/speculative-research');
  fs.mkdirSync(directory, { recursive: true });
  const file = path.join(directory, `${testName}-${process.pid}-${randomUUID()}.log`);
  fs.writeFileSync(file, `test=${testName}\n`);
  return file;
}

async function withRetainedLog(testName: string, body: () => Promise<void>): Promise<void> {
  const log = uniqueLog(testName);
  const state = () =>
    JSON.stringify(
      {
        spawns: daemon.spawns.map(request => ({
          metadata: request['metadata'],
          workingCopy: request['workingCopy'],
        })),
        cancelled: daemon.cancelled,
        sessions: [...daemon.sessions.values()].map(({ id, holdsWorkspace, continuesFrom }) => ({
          id,
          holdsWorkspace,
          continuesFrom,
        })),
        explorations: daemon.explorations,
      },
      null,
      2,
    );
  try {
    await body();
    fs.appendFileSync(log, `result=pass\n${state()}\n`);
  } catch (error) {
    fs.appendFileSync(log, `result=fail error=${String(error)}\n${state()}\n`);
    process.stderr.write(`test log: ${log} (${fs.statSync(log).size} bytes)\n`);
    throw error;
  }
}

/** `--answer id=label` for every candidate. */
function answerArgs(candidates: Array<[string, string]>): string[] {
  return candidates.flatMap(([id, label]) => ['--answer', `${id}=${label}`]);
}

/** The session the loop spawned to explore `answer`, read off the spawn metadata. */
function spawnFor(answer: string): { id: string; request: Record<string, unknown> } | undefined {
  const index = daemon.spawns.findIndex(
    request => (request['metadata'] as { answer?: string } | undefined)?.answer === answer,
  );
  return index < 0 ? undefined : { id: `ses-${index + 1}`, request: daemon.spawns[index] };
}

/** The session continuing `sessionId` in its workspace, if one was spawned. */
function continuationOf(sessionId: string): DaemonSession | undefined {
  return [...daemon.sessions.values()].find(session => session.continuesFrom === sessionId);
}

const AUDIENCES: Array<[string, string]> = [
  ['solo', 'Individuals tracking their own habits'],
  ['team', 'Small teams sharing goals'],
  ['family', 'Families with children'],
  ['enterprise', 'Enterprise wellness programmes'],
];

beforeEach(() => {
  resetDaemon();
  vi.spyOn(console, 'log').mockImplementation(() => {});
});

afterEach(() => {
  vi.restoreAllMocks();
});

describe('speculative research', () => {
  /**
   * Four speculative sessions, one answer, and the three excluded sessions are
   * cancelled with their workspaces released.
   *
   * Driven through `ah exec speculate` exactly as an operator runs it. The
   * answer selects `team`; the three other sessions must be cancelled through
   * the daemon — the call that stops the agent and releases the workspace —
   * and the record on the request must say which session explored each pruned
   * direction even though those sessions no longer exist. Fails if rejected
   * speculation keeps running or keeps its branch, which turns cheap
   * exploration into an accumulating cost.
   *
   * @tag fanout
   * @spec specs/Design-First-Product-Development.md
   */
  it('test_an_answer_cancels_the_branches_it_excludes', async () => {
    await withRetainedLog('answer-cancels-excluded-branches', async () => {
      daemon.answer = { response: { selectedOptions: ['team'] } };

      await executeLoop([
        '--question',
        'Who is the habit tracker for?',
        ...answerArgs(AUDIENCES),
        '--max-concurrent',
        '4',
        '--working-copy',
        'worktree',
        '--poll-ms',
        '1',
        'A habit tracker',
      ]);

      // Four branches, each in a workspace of its own (plus, after the
      // answer, the one continuation of the kept direction).
      const branches = daemon.spawns.filter(request => request['workingCopy'] !== 'inherit');
      expect(branches).toHaveLength(4);
      for (const request of branches) {
        expect(request['workingCopy']).toBe('worktree');
        expect(request['role']).toBe('research');
      }
      expect(daemon.spawns).toHaveLength(5);
      const team = spawnFor('team')!;
      const excluded = ['solo', 'family', 'enterprise'].map(answer => spawnFor(answer)!.id);

      // The three excluded sessions were cancelled through the daemon, and
      // nothing else was.
      expect([...daemon.cancelled].sort()).toEqual([...excluded].sort());
      for (const id of excluded) {
        expect(daemon.sessions.has(id), `${id} must be gone`).toBe(false);
      }
      // The chosen direction's research goes on, in its own workspace, which
      // is the only one still held.
      expect(daemon.sessions.has(team.id)).toBe(true);
      const continued = continuationOf(team.id)!;
      expect(held().map(session => session.id)).toEqual([continued.id]);

      // The request's record names every direction, its session, and what the
      // answer did to it — readable although three of the sessions are gone.
      expect(daemon.explorations.at(-1)).toEqual({
        maxConcurrent: 4,
        answers: AUDIENCES.map(([answer]) => ({
          answer,
          sessionId: spawnFor(answer)!.id,
          state: answer === 'team' ? 'kept' : 'pruned',
          ...(answer === 'team' ? { continuationId: continued.id } : {}),
        })),
      });
    });
  });

  /**
   * After an answer rules out a direction, no session continues researching it
   * and no branch for it remains held.
   *
   * The harder cases are the two a loop that merely RECORDED the exclusion
   * would get wrong: a branch whose agent had already finished its turn (it
   * no longer looks busy, but the daemon keeps its workspace until it is
   * cancelled), and a direction that was still queued under the bound when
   * the answer arrived (it must never be launched afterwards). Fails if
   * exclusion is recorded without being acted on, which is the difference
   * between pruning and annotating.
   *
   * @tag fanout
   * @spec specs/Design-First-Product-Development.md
   */
  it('test_an_excluded_direction_stops_consuming_resources', async () => {
    await withRetainedLog('excluded-direction-stops-consuming', async () => {
      // Every branch's turn ends at once: idle, but still holding a workspace.
      daemon.finishTurnsImmediately = true;
      // Two explore, three wait; the answer picks one of the waiting ones.
      daemon.answer = { response: { selectedOptions: ['family'] } };
      const candidates: Array<[string, string]> = [
        ...AUDIENCES,
        ['students', 'Students building study routines'],
      ];

      await executeLoop([
        '--question',
        'Who is the habit tracker for?',
        ...answerArgs(candidates),
        '--max-concurrent',
        '2',
        '--poll-ms',
        '1',
        'A habit tracker',
      ]);

      const explored = ['solo', 'team'].map(answer => spawnFor(answer)!.id);
      // Both explored directions were excluded. Their turns had ended, and they
      // were cancelled anyway, because they still held their branches.
      expect([...daemon.cancelled].sort()).toEqual([...explored].sort());
      // The excluded directions that were still queued were never launched —
      // not before the answer, and not after it.
      for (const answer of ['enterprise', 'students']) {
        expect(spawnFor(answer), `${answer} must never be launched`).toBeUndefined();
      }
      // The only branch held is the one the answer kept.
      const family = spawnFor('family')!;
      expect(held().map(session => session.id)).toEqual([family.id]);
      // No session anywhere is still researching an excluded direction.
      for (const session of daemon.sessions.values()) {
        const answer = (session.request['metadata'] as { answer: string }).answer;
        expect(answer).toBe('family');
      }
      const last = daemon.explorations.at(-1)!;
      expect(last.answers.filter(a => a.state === 'pruned').map(a => a.answer)).toEqual([
        'solo',
        'team',
        'enterprise',
        'students',
      ]);
      // A pruned queued direction records no session: it never had one.
      expect(last.answers.find(a => a.answer === 'students')).toEqual({
        answer: 'students',
        state: 'pruned',
      });
    });
  });

  /**
   * A reply that rules out one direction narrows the prompt the surviving
   * sessions are driven with rather than leaving them on their original
   * brief.
   *
   * Three directions; the answer keeps one (with a comment) and rules out two.
   * The surviving direction must be driven on with a narrowed brief that names
   * what was chosen, what was ruled out, and the user's comment, and that is
   * not its original brief: the next turn of the same work, continuing the kept
   * session in the workspace it holds once its turn has ended. A kept
   * direction that was still queued starts on the narrowed brief instead of the
   * speculative one. And a survivor whose narrowed brief cannot be started is a
   * failure, reported after the pruning is recorded. Fails if an answer only
   * deletes work, which spends the user's thinking time without buying
   * anything for the branches that remain.
   *
   * @tag fanout
   * @spec specs/Design-First-Product-Development.md
   */
  it('test_surviving_research_is_re_aimed_by_the_answer', async () => {
    await withRetainedLog('surviving-research-is-re-aimed', async () => {
      const three = AUDIENCES.slice(0, 3);
      daemon.answer = {
        response: { selectedOptions: ['team'] },
        comment: 'Teams of five to ten people',
      };
      // The daemon reports the kept turn over once before it has reaped it:
      // the continuation is refused once and must be retried, not abandoned.
      daemon.unreapedRefusals = 1;
      await executeLoop([
        '--question',
        'Who is the habit tracker for?',
        ...answerArgs(three),
        '--poll-ms',
        '1',
        'A habit tracker',
      ]);

      const team = daemon.sessions.get(spawnFor('team')!.id)!;
      // The original brief was speculative and named the other directions as
      // someone else's work…
      expect(team.prompt).toContain('Your direction: team');
      expect(team.prompt).not.toContain('Re-aimed by the user');
      // …and the answer drove the direction on with exactly one narrowed
      // brief: the next turn of the same work, continuing the kept session in
      // the workspace it holds, started only once its turn had ended (the
      // double refuses an inherited workspace whose agent is still running).
      const continuations = daemon.spawns.filter(request => request['workingCopy'] === 'inherit');
      expect(continuations).toHaveLength(1);
      expect(continuations[0]['continuesFrom']).toBe(team.id);
      const narrowed = String(continuations[0]['prompt']);
      expect(narrowed).not.toBe(team.prompt);
      expect(narrowed).toContain('Re-aimed by the user');
      expect(narrowed).toContain('They chose: Small teams sharing goals');
      expect(narrowed).toContain(
        'They ruled out: Individuals tracking their own habits; Families with children',
      );
      expect(narrowed).toContain('Teams of five to ten people');
      // The continuation holds the workspace now, and nothing continues the
      // directions the answer pruned.
      const continued = continuationOf(team.id)!;
      expect(held().map(session => session.id)).toEqual([continued.id]);
      expect(daemon.cancelled).toHaveLength(2);
      expect(daemon.explorations.at(-1)!.answers.find(a => a.answer === 'team')).toEqual({
        answer: 'team',
        sessionId: team.id,
        state: 'kept',
        continuationId: continued.id,
      });

      // A kept direction still queued under the bound starts re-aimed.
      resetDaemon();
      daemon.answer = { response: { selectedOptions: ['team'] } };
      await executeLoop([
        '--question',
        'Who is the habit tracker for?',
        ...answerArgs(three),
        '--max-concurrent',
        '1',
        '--poll-ms',
        '1',
        'A habit tracker',
      ]);
      const launched = spawnFor('team')!;
      expect(String(launched.request['prompt'])).toContain('Re-aimed by the user');
      expect(String(launched.request['prompt'])).toContain('They chose: Small teams sharing goals');

      // A survivor whose narrowed brief cannot be started fails the run —
      // after the pruning was carried out and recorded.
      resetDaemon();
      daemon.answer = { response: { selectedOptions: ['team'] } };
      daemon.acceptContinuations = false;
      await expect(
        executeLoop([
          '--question',
          'Who is the habit tracker for?',
          ...answerArgs(three),
          '--poll-ms',
          '1',
          'A habit tracker',
        ]),
      ).rejects.toBeInstanceOf(ReaimRefusedError);
      expect(daemon.cancelled).toHaveLength(2);
    });
  });

  /**
   * More candidate answers than the configured bound queues the excess rather
   * than launching all of them.
   *
   * Six candidates under a bound of two: exactly two branches are held while
   * the question is pending, the other four are recorded as queued with no
   * session, and no record the loop writes ever has more than two exploring.
   * The same scaffolding with a bound of zero is refused before anything is
   * spawned. Fails if "isolation is cheap" is read as "isolation is free".
   *
   * @tag fanout
   * @spec specs/Design-First-Product-Development.md
   */
  it('test_speculation_respects_a_concurrency_bound', async () => {
    await withRetainedLog('speculation-respects-a-bound', async () => {
      const six: Array<[string, string]> = [
        ...AUDIENCES,
        ['students', 'Students'],
        ['clinics', 'Clinics'],
      ];
      daemon.answer = { response: { selectedOptions: ['solo'] } };
      daemon.pendingReads = 5;

      await executeLoop([
        '--question',
        'Who is the habit tracker for?',
        ...answerArgs(six),
        '--max-concurrent',
        '2',
        '--poll-ms',
        '1',
        'A habit tracker',
      ]);

      expect(daemon.maxHeldBeforeAnswer).toBe(2);
      // While pending, the record held two exploring and four queued.
      const pending = daemon.explorations.filter(record =>
        record.answers.every(a => a.state === 'queued' || a.state === 'exploring'),
      );
      const fullest = pending.at(-1)!;
      expect(fullest.maxConcurrent).toBe(2);
      expect(fullest.answers.filter(a => a.state === 'exploring')).toHaveLength(2);
      const queued = fullest.answers.filter(a => a.state === 'queued');
      expect(queued.map(a => a.answer)).toEqual(['family', 'enterprise', 'students', 'clinics']);
      for (const branch of queued) expect(branch).not.toHaveProperty('sessionId');
      for (const record of daemon.explorations) {
        expect(record.answers.filter(a => a.state === 'exploring').length).toBeLessThanOrEqual(2);
      }
      // The answer kept an explored direction; the queued excess never ran —
      // the only spawn after the two branches is the kept one's continuation.
      expect(daemon.spawns).toHaveLength(3);
      expect(daemon.spawns[2]['workingCopy']).toBe('inherit');

      // The same plan with no room at all is refused before anything launches.
      resetDaemon();
      await expect(
        speculate({
          feedbackId: 'fb-1',
          directions: six.map(([answer, label]) => ({ answer, label })),
          maxConcurrent: 0,
          spawn: { role: 'research' },
          explorePrompt: () => 'explore',
          reaimPrompt: () => 'narrowed',
          pollMs: 1,
        }),
      ).rejects.toBeInstanceOf(SpeculationPlanError);
      expect(daemon.spawns).toHaveLength(0);
      expect(daemon.explorations).toHaveLength(0);
    });
  });
});
