/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
 *
 * A scripted daemon for the review loop's tests: `@agent-harbor/sdk` plus the
 * `ah` commands the loop shells out to.
 *
 * `ah-lib/loops/review-fan-out.ts` launches every reviewer as a session through
 * the orchestration SDK, and hands the coordinator merge and the teardown to
 * `ah review merge` / `ah review cleanup`. These tests are about the LOOP —
 * which reviewers it launches, in what tree, how many at once, when it nudges,
 * what it keeps, what it tells the dispatcher — so the daemon is scripted here
 * and the loop is real. What the daemon does is pinned on the Rust side
 * (`crates/ah-rest-server`, `sub_session_workspace`) and end to end by
 * `tests/e2e-tests/review-conformance`, which runs a real one.
 *
 * Scripted honestly where it matters:
 *
 * - A session that asks for a workspace of its own gets a REAL `git worktree`
 *   of the caller's repository, on the branch it named, recorded on its session
 *   the way the executor records one (`ah.workspace.*` labels) — so collection
 *   and archiving run against real git.
 * - A reviewer "runs" in the tree its session record names: it writes its
 *   report there, at the path the loop told it, and may commit.
 * - `ah` is a script (`AH_BIN`) that records its argv and answers
 *   `review merge --json` with a scripted outcome.
 *
 * Mocked in a test with
 * `vi.mock('@agent-harbor/sdk', () => import('./review-sdk-double.js'))`, and
 * configured through {@link world}.
 */

import { spawnSync } from 'child_process';
import * as fs from 'fs';
import * as path from 'path';

/** What one reviewer does when its session runs. */
export interface ReviewerScript {
  /**
   * The report's verdict, or `invalid` (not JSON), or `none` (no report).
   * `pass-with-blocking` is a report whose `verdict` and summary say pass but
   * whose `blocking_issues` is not empty — structurally a failure.
   */
  report?: 'pass' | 'fail' | 'pass-with-blocking' | 'invalid' | 'none';
  /** Commit a fix in its tree. */
  commit?: boolean;
  /** How the session ends. */
  status?: 'completed' | 'failed';
  /** Never end on its own (until cancelled). */
  hang?: boolean;
  /** On a follow-up (nudge) session: what the report becomes. */
  nudgedReport?: 'pass' | 'fail' | 'invalid';
  /** Destroy its own tree once done — a clone the loop can no longer reach. */
  destroy?: boolean;
}

/** One spawn the loop made. */
export interface SpawnCall {
  id: string;
  request: Record<string, unknown>;
  reviewer: string;
  execPath: string;
  startedAt: number;
  endedAt: number;
}

interface SessionState {
  id: string;
  status: string;
  labels: Record<string, string>;
  done: Promise<void>;
  finish: (status: string) => void;
}

/** The scripted world, reset by each test. */
export const world = {
  repoRoot: '',
  runDir: '',
  runId: 'scripted-run',
  scripts: {} as Record<string, ReviewerScript>,
  launchDelayMs: 40,
  spawns: [] as SpawnCall[],
  sessions: new Map<string, SessionState>(),
  cancelled: [] as string[],
  /** Every SDK call the loop made, by method name, in order. */
  sdkCalls: [] as string[],
  /**
   * When set, a session does not end until `ah session logs --follow <id>` has
   * been recorded in this `ah` log (or 10s pass) — so a test can see where the
   * loop sent each reviewer's console before the follower is stopped.
   */
  awaitFollowerIn: undefined as string | undefined,
  /**
   * The run manifest as it stood while each follow-up (nudge) session ran,
   * by session id — what `ah review cleanup` would have read had the loop
   * died at that moment.
   */
  manifestDuringFollowUp: {} as Record<string, string | null>,
  active: 0,
  peak: 0,
  counter: 0,

  reset(options: { repoRoot: string; runDir: string; runId?: string }): void {
    this.repoRoot = options.repoRoot;
    this.runDir = options.runDir;
    this.runId = options.runId ?? 'scripted-run';
    this.scripts = {};
    this.launchDelayMs = 40;
    this.spawns = [];
    this.sessions = new Map();
    this.cancelled = [];
    this.sdkCalls = [];
    this.awaitFollowerIn = undefined;
    this.manifestDuringFollowUp = {};
    this.active = 0;
    this.peak = 0;
    this.counter = 0;
  },

  /** The first spawn of each reviewer, in spawn order. */
  launches(): SpawnCall[] {
    return this.spawns.filter(spawn => !spawn.request.continuesFrom);
  },
};

function git(cwd: string, args: string[]): string {
  const result = spawnSync('git', ['-C', cwd, ...args], { encoding: 'utf8' });
  if (result.status !== 0) {
    throw new Error(`git ${args.join(' ')} in ${cwd} failed: ${result.stderr}`);
  }
  return (result.stdout ?? '').trim();
}

function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms));
}

/** Where the loop tells a reviewer to report, in the tree it runs in. */
function reportPathFor(reviewer: string, isolated: boolean, execPath: string): string {
  return isolated
    ? path.join(execPath, 'target', 'ah-review', world.runId, `ah-review-${reviewer}.json`)
    : path.join(world.runDir, `ah-review-${reviewer}.json`);
}

function writeReport(
  file: string,
  verdict: 'pass' | 'fail' | 'pass-with-blocking' | 'invalid',
  fixPath?: string,
): void {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  if (verdict === 'invalid') {
    fs.writeFileSync(file, 'not json');
    return;
  }
  fs.writeFileSync(
    file,
    JSON.stringify({
      verdict: verdict === 'pass-with-blocking' ? 'pass' : verdict,
      summary:
        verdict === 'pass-with-blocking'
          ? 'scripted pass: all good, ship it'
          : `scripted ${verdict}`,
      blocking_issues: verdict === 'pass' ? [] : [{ title: 'a defect' }],
      warnings: [],
      fixes_applied: fixPath
        ? [{ path: fixPath, description: 'a fix', verification: 'just test-rust-single x' }]
        : [],
    }),
  );
}

/** `sdk.spawnSession`. */
async function spawnSession(request: Record<string, unknown>): Promise<Record<string, unknown>> {
  world.sdkCalls.push('spawnSession');
  const id = `session-${++world.counter}`;
  const metadata = (request.metadata ?? {}) as { reviewer?: string };
  const reviewer = metadata.reviewer ?? `reviewer-${world.counter}`;
  const workspace = request.workspace as
    | { workingCopy?: string; branch?: string; sameAs?: string }
    | undefined;
  const labels: Record<string, string> = {};
  let execPath = world.repoRoot;
  let isolated = false;
  if (workspace?.workingCopy) {
    isolated = true;
    const branch = workspace.branch ?? `ah-review-${reviewer}`;
    execPath = path.join(path.dirname(world.runDir), 'workspaces', `${reviewer}-${id}`);
    fs.mkdirSync(path.dirname(execPath), { recursive: true });
    git(world.repoRoot, ['worktree', 'add', '-q', '-b', branch, execPath]);
    Object.assign(labels, {
      'ah.workspace.state': 'ready',
      'ah.workspace.path': execPath,
      'ah.workspace.workingCopy': workspace.workingCopy,
      'ah.workspace.provider': 'git',
      'ah.workspace.taskBranch': branch,
      'ah.workspace.baseCommit': git(execPath, ['rev-parse', 'HEAD']),
      'ah.workspace.cleanupToken': `token-${reviewer}`,
    });
  } else if (workspace?.sameAs) {
    const previous = world.sessions.get(workspace.sameAs);
    if (!previous) throw new Error(`sameAs names unknown session ${workspace.sameAs}`);
    Object.assign(labels, previous.labels);
    execPath = previous.labels['ah.workspace.path'] ?? world.repoRoot;
    isolated = true;
  }
  let finish: (status: string) => void = () => undefined;
  const state: SessionState = {
    id,
    status: 'running',
    labels,
    done: new Promise<void>(resolve => {
      finish = (status: string) => {
        if (state.status !== 'running') return;
        state.status = status;
        resolve();
      };
    }),
    finish: status => finish(status),
  };
  world.sessions.set(id, state);
  const call: SpawnCall = {
    id,
    request,
    reviewer,
    execPath,
    startedAt: Date.now(),
    endedAt: 0,
  };
  world.spawns.push(call);
  world.active += 1;
  world.peak = Math.max(world.peak, world.active);

  // The reviewer itself.
  const script = world.scripts[reviewer] ?? {};
  const followUp = Boolean(request.continuesFrom);
  void (async () => {
    await sleep(world.launchDelayMs);
    if (script.hang && !followUp) return;
    if (followUp) {
      const manifest = path.join(world.runDir, 'parallel-reviewers.json');
      world.manifestDuringFollowUp[id] = fs.existsSync(manifest)
        ? fs.readFileSync(manifest, 'utf8')
        : null;
    }
    const report = reportPathFor(reviewer, isolated, execPath);
    let fixPath: string | undefined;
    if (script.commit && !followUp) {
      fixPath = `fix-${reviewer}.txt`;
      fs.writeFileSync(path.join(execPath, fixPath), `${reviewer} fixed it\n`);
      git(execPath, ['add', fixPath]);
      git(execPath, [
        '-c',
        'user.email=r@test.invalid',
        '-c',
        'user.name=R',
        'commit',
        '-qm',
        `review(${reviewer}): fix`,
      ]);
    }
    const verdict = followUp ? (script.nudgedReport ?? 'pass') : (script.report ?? 'pass');
    if (verdict !== 'none') writeReport(report, verdict, fixPath);
    if (script.destroy) fs.rmSync(execPath, { recursive: true, force: true });
    if (world.awaitFollowerIn) await followerStarted(world.awaitFollowerIn, id);
    state.finish(followUp ? 'completed' : (script.status ?? 'completed'));
  })();
  void state.done.then(() => {
    world.active -= 1;
    call.endedAt = Date.now();
  });
  return { id, status: 'queued', task: { labels } };
}

/** Wait (up to 10s) until `ah session logs --follow <sessionId>` is in `log`. */
async function followerStarted(log: string, sessionId: string): Promise<void> {
  for (let waited = 0; waited < 10_000; waited += 20) {
    const followed = ahCalls(log).some(
      call => call[0] === 'session' && call[1] === 'logs' && call.includes(sessionId),
    );
    if (followed) return;
    await sleep(20);
  }
}

/** `sdk.readSession`. */
async function readSession(sessionId: string): Promise<Record<string, unknown>> {
  world.sdkCalls.push('readSession');
  const state = world.sessions.get(sessionId);
  if (!state) throw new Error(`no session ${sessionId}`);
  return { id: sessionId, status: state.status, task: { labels: state.labels } };
}

/** `sdk.subscribeEvents`: one terminal status frame once the session ends. */
async function* subscribeEvents(sessionId: string): AsyncGenerator<unknown> {
  world.sdkCalls.push('subscribeEvents');
  const state = world.sessions.get(sessionId);
  if (!state) throw new Error(`no session ${sessionId}`);
  await state.done;
  yield { type: 'status', status: state.status };
}

/** `sdk.cancelSession`. */
async function cancelSession(sessionId: string): Promise<undefined> {
  world.sdkCalls.push('cancelSession');
  world.cancelled.push(sessionId);
  world.sessions.get(sessionId)?.finish('cancelled');
  return undefined;
}

export const sdk = {
  spawnSession,
  readSession,
  subscribeEvents,
  cancelSession,
};

/**
 * A fake `ah` for `AH_BIN`: records every invocation's argv as one JSON line in
 * `log`, answers `review merge --json` with `mergeAnswer` (a JSON object), and
 * succeeds at everything else (`review cleanup`, `session logs`, `session
 * watch`). Returns the script's path.
 */
export function fakeAh(dir: string, log: string, mergeAnswer: Record<string, unknown>): string {
  const answer = path.join(dir, 'merge-answer.json');
  fs.writeFileSync(answer, JSON.stringify(mergeAnswer));
  const script = path.join(dir, 'fake-ah.cjs');
  fs.writeFileSync(
    script,
    [
      '#!/usr/bin/env node',
      "const fs = require('fs');",
      // Where this invocation's stdout points, so a test can tell a console
      // the loop handed the terminal from one it sent to a log file.
      'let out = null;',
      'try { const st = fs.fstatSync(1); out = { dev: st.dev, ino: st.ino }; } catch {}',
      `fs.appendFileSync(${JSON.stringify(`${log}.stdout`)}, JSON.stringify({ argv: process.argv.slice(2), stdout: out }) + '\\n');`,
      // Recorded second: a test that sees the argv also sees the stdout.
      `fs.appendFileSync(${JSON.stringify(log)}, JSON.stringify(process.argv.slice(2)) + '\\n');`,
      'const args = process.argv.slice(2);',
      "if (args[0] === 'review' && args[1] === 'merge') {",
      `  process.stdout.write('merging\\n' + fs.readFileSync(${JSON.stringify(answer)}, 'utf8') + '\\n');`,
      '}',
      'process.exit(0);',
      '',
    ].join('\n'),
  );
  fs.chmodSync(script, 0o755);
  return script;
}

/** Where a file descriptor or file points: its device and inode. */
export interface FileIdentity {
  dev: number;
  ino: number;
}

/** The identity of `fd` (or of the file at a path), for comparing against {@link ahStdout}. */
export function fileIdentity(target: number | string): FileIdentity {
  const stat = typeof target === 'number' ? fs.fstatSync(target) : fs.statSync(target);
  return { dev: stat.dev, ino: stat.ino };
}

/** Every recorded `ah` invocation's argv with what its stdout was. */
export function ahStdout(log: string): Array<{ argv: string[]; stdout: FileIdentity | null }> {
  const file = `${log}.stdout`;
  if (!fs.existsSync(file)) return [];
  return fs
    .readFileSync(file, 'utf8')
    .split('\n')
    .filter(line => line.trim())
    .map(line => JSON.parse(line) as { argv: string[]; stdout: FileIdentity | null });
}

/** The argv of every recorded `ah` invocation. */
export function ahCalls(log: string): string[][] {
  if (!fs.existsSync(log)) return [];
  return fs
    .readFileSync(log, 'utf8')
    .split('\n')
    .filter(line => line.trim())
    .map(line => JSON.parse(line) as string[]);
}
