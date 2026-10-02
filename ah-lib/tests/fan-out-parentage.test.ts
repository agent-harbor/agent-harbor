/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Who a spawned session's parent is, decided by the SPAWN PATH rather than by
 * whichever call site happened to remember.
 *
 * ## The defect these tests pin
 *
 * `SpawnSessionRequest.parentSessionIds` existed in the SDK
 * (`js-libs/sdk/src/index.ts`) and the REST handler read it and wrote it to the
 * session row (`crates/ah-rest-server/src/handlers/sdk.rs`). No `ah-lib` caller
 * set it. So every fan-out through `runSession` / `runSessionsConcurrently` —
 * which is how `research`, `spec`, `plan`, `implement`, `design` and
 * `milestone-execution` spawn their sub-agents — created sessions with no
 * recorded parent, and the filed issue "a parent cannot see that its session
 * fanned out" understated the problem by a level: there was nothing recorded to
 * expose.
 *
 * ## What is real here and what is scripted
 *
 * Everything in `ah-lib` is real: the spawn helper, the enclosing-session
 * resolution, the concurrency limiter, the completion wait. The ONLY scripted
 * component is the `@agent-harbor/sdk` client, which is the HTTP seam — the same
 * seam `tests/milestone-review-isolation.test.ts` scripts, and for the same
 * reason. What the assertions read is the request body that reached that seam,
 * because that body is what the ledger is built from: `create_sub_session`
 * stores `request.parent_session_ids` verbatim onto the session row.
 *
 * The end-to-end half of the same claim — that the rows really do land parented
 * in the ledger the daemon serves — is
 * `tests/e2e-tests/loop-modes/tests/fan_out_parentage.rs`. This file is the
 * lowest layer; that one is the seam.
 */

import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as path from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { readCompletedSession } from './session-double.js';

/** Every spawn request that reached the SDK seam, in spawn order. */
const spawned: Array<Record<string, unknown>> = [];

/** How many sessions the double has minted, so each id is distinguishable. */
let minted = 0;

vi.mock('@agent-harbor/sdk', () => ({
  sdk: {
    spawnSession: async (request: Record<string, unknown>) => {
      spawned.push(request);
      minted += 1;
      return { id: `ses-${minted}`, status: 'queued' };
    },
    // A terminal status FRAME, then the durable read the loops insist on. See
    // `./session-double.ts` for why a double that omits `readSession` makes the
    // suite hang rather than fail.
    subscribeEvents: async function* () {
      yield { type: 'status', status: 'completed' };
    },
    readSession: readCompletedSession,
    cancelSession: async () => {},
  },
}));

const { runSession, runSessionsConcurrently } = await import('../loops/utils.js');
// The resolver, imported from its own module — the SAME instance `runSession`
// holds, so clearing its cache here is what clearing it would be in production.
const { ENCLOSING_SESSION_ENV, parentSessionIdsFor, readSpawnOrigin, resetSpawnOriginForTests } =
  await import('../loops/spawn-parentage.js');

/** A unique log file per test, per `AGENTS.md` §"Test writing guidelines". */
function uniqueLog(testName: string): string {
  const directory = path.resolve(process.cwd(), 'target/test-logs/ah-lib/fan-out-parentage');
  fs.mkdirSync(directory, { recursive: true });
  const file = path.join(directory, `${testName}-${process.pid}-${randomUUID()}.log`);
  fs.writeFileSync(file, `test=${testName}\n`);
  return file;
}

async function withRetainedLog(testName: string, body: () => Promise<void>): Promise<void> {
  const log = uniqueLog(testName);
  try {
    await body();
    fs.appendFileSync(log, `result=pass spawns=${JSON.stringify(spawned)}\n`);
  } catch (error) {
    fs.appendFileSync(log, `result=fail error=${String(error)}\n`);
    fs.appendFileSync(log, `spawns=${JSON.stringify(spawned, null, 2)}\n`);
    process.stderr.write(`test log: ${log} (${fs.statSync(log).size} bytes)\n`);
    throw error;
  }
}

/** Run as a process that is NOT inside any session. */
function detachedProcess(): void {
  vi.stubEnv(ENCLOSING_SESSION_ENV, '');
  resetSpawnOriginForTests();
}

/** Run as the process of session `sessionId` — the grandchild's spawner. */
function processOfSession(sessionId: string): void {
  vi.stubEnv(ENCLOSING_SESSION_ENV, sessionId);
  resetSpawnOriginForTests();
}

beforeEach(() => {
  spawned.length = 0;
  minted = 0;
});

afterEach(() => {
  vi.unstubAllEnvs();
  resetSpawnOriginForTests();
});

describe('fan-out parentage', () => {
  /**
   * A workflow spawning three sub-sessions through `runSessionsConcurrently`
   * produces three rows whose parent is the enclosing session, with no call
   * site passing `parentSessionIds`.
   *
   * @tag fanout
   * @spec specs/Task-Orchestration-SDK.md
   */
  it('test_ah_lib_fan_out_records_parentage_without_call_site_opt_in', async () => {
    await withRetainedLog('fan-out-records-parentage', async () => {
      processOfSession('ses-enclosing');

      // Exactly the shape every fan-out call site writes today: a role, a
      // prompt, and NO parentage. `rigid/design.ts` and
      // `milestone-execution.ts` both build theirs this way.
      const requests = ['Minimalist', 'Brutalist', 'Editorial'].map(style => ({
        label: `explore ${style}`,
        request: { role: 'implementation' as const, prompt: `Your assigned direction: ${style}` },
      }));
      for (const { request } of requests) {
        expect(request).not.toHaveProperty('parentSessionIds');
      }

      const sessions = await runSessionsConcurrently(requests);

      expect(sessions.map(session => session.id)).toEqual(['ses-1', 'ses-2', 'ses-3']);
      expect(spawned).toHaveLength(3);
      for (const request of spawned) {
        expect(request['parentSessionIds']).toEqual(['ses-enclosing']);
      }
      // Each sibling is a separate request object: a helper that mutated the
      // caller's literal, or that shared one array between siblings, would pass
      // the assertion above and still be wrong the first time a caller reused a
      // request.
      const arrays = new Set(spawned.map(request => request['parentSessionIds']));
      expect(arrays.size).toBe(3);
    });
  });

  /**
   * No `ah-lib` loop names `parentSessionIds` itself.
   *
   * The literal reading of "without call site opt-in". The assertion above
   * proves the helper records parentage; this one proves the tree did not go
   * back to asking call sites to, which is the regression that would make the
   * helper's work invisible one file at a time.
   *
   * @tag fanout
   * @spec specs/Task-Orchestration-SDK.md
   */
  it('no ah-lib loop names parentSessionIds itself', () => {
    const loops = path.resolve(import.meta.dirname, '../loops');
    // The two files that are ALLOWED to name it: the resolver that owns the
    // decision, and the spawn helper that applies it.
    const owners = new Set(['spawn-parentage.ts', 'utils.ts']);
    const offenders: string[] = [];
    const walk = (dir: string): void => {
      for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
        const full = path.join(dir, entry.name);
        if (entry.isDirectory()) {
          walk(full);
        } else if (entry.name.endsWith('.ts') && !owners.has(path.relative(loops, full))) {
          if (fs.readFileSync(full, 'utf8').includes('parentSessionIds')) {
            offenders.push(path.relative(loops, full));
          }
        }
      }
    };
    walk(loops);
    expect(offenders).toEqual([]);
  });

  /**
   * A sub-session that spawns its own sub-session yields a two-level chain.
   *
   * The grandchild is spawned by a DIFFERENT process from its parent — in
   * production, the `ah exec` the sub-session's own agent runs — so the second
   * half models that process's environment rather than forking one. The
   * mechanism under test is entirely the resolution, and a real fork would buy
   * nothing but a process per assertion.
   *
   * @tag fanout
   * @spec specs/Task-Orchestration-SDK.md
   */
  it('test_a_grandchild_is_parented_to_its_spawner_not_to_the_root', async () => {
    await withRetainedLog('grandchild-parented-to-its-spawner', async () => {
      processOfSession('ses-root');
      const child = await runSession('explore', {
        role: 'implementation',
        prompt: 'fan out once',
      });
      expect(spawned[0]?.['parentSessionIds']).toEqual(['ses-root']);

      // Now we ARE the child, and we spawn.
      processOfSession(child.id);
      const grandchild = await runSession('explore deeper', {
        role: 'implementation',
        prompt: 'fan out again',
      });

      expect(spawned).toHaveLength(2);
      // Parented to its spawner…
      expect(spawned[1]?.['parentSessionIds']).toEqual([child.id]);
      // …and NOT flattened to the root. This is the assertion that fails when
      // depth is capped at one, which is what made a live grandchild invisible
      // while it shared workspace clone `branch-a68cc00b` with its parent.
      expect(spawned[1]?.['parentSessionIds']).not.toContain('ses-root');
      expect(grandchild.id).not.toBe(child.id);
    });
  });

  /**
   * Spawning with no enclosing session records no parent and does not inherit a
   * stale id from the environment.
   *
   * Three spellings of "there is no enclosing session" are checked, because the
   * defect this guards against is an unset variable being read as "root" by
   * accident: absent, empty, and whitespace-only all have to be the same
   * DECISION, and none of them may produce an edge.
   *
   * @tag fanout
   * @spec specs/Task-Orchestration-SDK.md
   */
  it('test_a_spawn_outside_any_session_is_parentless_not_misparented', async () => {
    await withRetainedLog('spawn-outside-any-session-is-parentless', async () => {
      // The decision itself, before any spawn: three spellings of absence, one
      // answer — and `detached` is that ANSWER rather than the lack of one.
      for (const env of [
        {},
        { [ENCLOSING_SESSION_ENV]: '' },
        { [ENCLOSING_SESSION_ENV]: ' \t ' },
      ]) {
        expect(readSpawnOrigin(env)).toEqual({ kind: 'detached' });
        expect(parentSessionIdsFor(readSpawnOrigin(env))).toEqual([]);
      }
      // A named session is the OTHER answer, so the two are distinguishable
      // rather than one being "whatever is left over".
      expect(readSpawnOrigin({ [ENCLOSING_SESSION_ENV]: ' ses-7 ' })).toEqual({
        kind: 'session',
        sessionId: 'ses-7',
      });

      for (const absence of [undefined, '', '   ']) {
        spawned.length = 0;
        if (absence === undefined) {
          vi.stubEnv(ENCLOSING_SESSION_ENV, undefined as unknown as string);
        } else {
          vi.stubEnv(ENCLOSING_SESSION_ENV, absence);
        }
        resetSpawnOriginForTests();

        await runSession('top-level phase', { role: 'planning', prompt: 'plan it' });

        expect(spawned).toHaveLength(1);
        // Absent, not `[]`: what reaches the ledger says "no parent" in the one
        // way the REST contract spells it, rather than in a second way a reader
        // has to know to treat as equivalent.
        expect(spawned[0]).not.toHaveProperty('parentSessionIds');
      }

      // And the id that WAS in the environment for an earlier run does not
      // survive into a detached one: the resolution is per process, and a
      // detached process resolves to detached however it got there.
      processOfSession('ses-stale');
      await runSession('a session-bound phase', { role: 'planning', prompt: 'plan it' });
      expect(spawned.at(-1)?.['parentSessionIds']).toEqual(['ses-stale']);
      detachedProcess();
      await runSession('a detached phase', { role: 'planning', prompt: 'plan it' });
      expect(spawned.at(-1)).not.toHaveProperty('parentSessionIds');
    });
  });
});
