// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-M1 — the promotion monitor's phase model and its GitHub GraphQL reader
 * (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The fixtures under `fixtures/promotion-monitor/` are GraphQL responses
 * captured once, on 2026-11-04, from the metacraft-labs repositories of that
 * day's promotion campaign, with the query the reader sends. Each repository's
 * expected phase was computed by dotfiles `bin/promotion-status` `classify`
 * (the reference this plugin ports) with its clock frozen at the capture time,
 * so the expectations do not come from the code under test. Two phases did not
 * occur in the capture; their fixtures are a real repository with one
 * documented field edited (see the fixtures' README.md).
 *
 * The reader is driven through an injected `fetch` that replays those recorded
 * responses, so no test touches the network.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
  PHASES,
  STALE_HOURS,
  byUrgency,
  classify,
  hoursSince,
  nameDate,
} from '../plugins/promotion-monitor/phases.mjs';
import {
  DEFAULT_BATCH,
  GithubGraphqlError,
  buildQuery,
  createGithubReader,
} from '../plugins/promotion-monitor/github-graphql.mjs';
import { collectRows } from '../plugins/promotion-monitor/index.mjs';
import { referencePluginsDir } from './helpers.js';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-promotion-monitor-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
  );
  appendFileSync(logPath, '');
  failed = false;
  context.onTestFailed(() => {
    failed = true;
  });
});

afterEach(() => {
  if (failed) console.error(`test log: ${logPath} (${statSync(logPath).size} bytes)`);
});

// ---- fixtures ---------------------------------------------------------------

const FIXTURES = fileURLToPath(new URL('./fixtures/promotion-monitor', import.meta.url));
const CAPTURED = join(FIXTURES, 'captured-2026-11-04');

interface Expected {
  phase: string;
  stabilisation: string | null;
  pr: number | null;
}
interface BatchEntry {
  file: string;
  capturedAt: string;
  repos: string[];
}
interface Index {
  capturedAt: string;
  batches: BatchEntry[];
  expected: Record<string, Expected>;
}
interface Captured {
  repo: string;
  facts: any;
  errors: any[];
  nowMs: number;
  expected: Expected;
}

function readJson(path: string): any {
  return JSON.parse(readFileSync(path, 'utf8'));
}

const INDEX: Index = readJson(join(CAPTURED, 'index.json'));
const BATCH_TEXT = new Map(
  INDEX.batches.map(b => [b.file, readFileSync(join(CAPTURED, b.file), 'utf8')]),
);

/** Every captured repository with its recorded node, errors, capture time and expectation. */
const CAPTURES: Map<string, Captured> = new Map();
for (const b of INDEX.batches) {
  const body = JSON.parse(BATCH_TEXT.get(b.file)!);
  b.repos.forEach((repo, j) => {
    const alias = `r${j}`;
    CAPTURES.set(repo, {
      repo,
      facts: body.data[alias] ?? null,
      errors: (body.errors ?? []).filter((e: any) => e.path?.[0] === alias),
      nowMs: Date.parse(b.capturedAt),
      expected: INDEX.expected[repo]!,
    });
  });
}

function captured(repo: string): Captured {
  const c = CAPTURES.get(repo);
  if (!c) throw new Error(`no captured fixture for ${repo}`);
  return c;
}

interface Derived {
  repo: string;
  capturedAt: string;
  edit: string;
  derivedFrom: { batch: string; alias: string; repo: string };
  expected: Expected;
  response: { data: { r0: any } };
}
const DERIVED: Derived[] = ['pr-green.json', 'pr-closed-unmerged.json'].map(f =>
  readJson(join(FIXTURES, 'derived', f)),
);

/** promotion-status prints `unknown` / `no-agents-branch` in its phase column. */
function phaseOrReason(row: { phase: string | null; unclassified?: string }): string {
  return row.phase ?? row.unclassified!;
}

const clone = <T>(v: T): T => structuredClone(v);

// ---- the phase model --------------------------------------------------------

describe('promotion-monitor phase model', () => {
  it('each recorded fixture yields its recorded phase', () => {
    const seen = new Set<string>();
    for (const c of CAPTURES.values()) {
      const row = classify(c.repo, c.facts, c.nowMs);
      log(`${c.repo}: ${phaseOrReason(row)} (recorded ${c.expected.phase})`);
      expect(phaseOrReason(row), c.repo).toBe(c.expected.phase);
      expect(row.stabilisation ?? null, c.repo).toBe(c.expected.stabilisation);
      expect(row.pr?.number ?? null, c.repo).toBe(c.expected.pr);
      seen.add(phaseOrReason(row));
    }
    for (const d of DERIVED) {
      // The derived fixture's source is a real capture with one field edited.
      expect(captured(d.derivedFrom.repo).facts).not.toEqual(d.response.data.r0);
      const row = classify(d.repo, d.response.data.r0, Date.parse(d.capturedAt));
      log(`${d.repo} [derived: ${d.edit}]: ${phaseOrReason(row)}`);
      expect(phaseOrReason(row), d.edit).toBe(d.expected.phase);
      expect(row.stabilisation ?? null).toBe(d.expected.stabilisation);
      expect(row.pr?.number ?? null).toBe(d.expected.pr);
      seen.add(phaseOrReason(row));
    }

    // Anti-vacuity: the capture is the whole campaign, and the fixtures cover
    // every phase (plus the two unclassified reasons).
    expect(CAPTURES.size).toBe(99);
    for (const phase of PHASES) expect(seen, `no fixture for ${phase}`).toContain(phase);
    expect(seen).toContain('unknown');
    expect(seen).toContain('no-agents-branch');
  });

  it('a branch cut today from an old agents tip is stabilising, not stale', () => {
    // Real captures: each branch was created on 2026-11-04 from an agents tip
    // committed days earlier.
    for (const repo of [
      'nim-shm-queue',
      'codetracer-vscode-extension',
      'codetracer-ruby-recorder',
    ]) {
      const c = captured(repo);
      const branch = c.facts.a2d.nodes.find((b: any) => b.name === 'agents-to-dev-2026-11-04');
      const tipAge = hoursSince(branch.target.committedDate, c.nowMs);
      const nameAge = hoursSince(nameDate(branch.name), c.nowMs);
      log(`${repo}: tip ${tipAge.toFixed(1)} h, name ${nameAge.toFixed(1)} h`);
      // The premise: the tip alone is older than the threshold, the name is not.
      expect(tipAge).toBeGreaterThan(STALE_HOURS);
      expect(nameAge).toBeLessThan(STALE_HOURS);

      const row = classify(repo, c.facts, c.nowMs);
      expect(row.phase).toBe('stabilising');
      expect(row.stabilisation).toBe('agents-to-dev-2026-11-04');
      expect(row.branches[0].tipAgeHours).toBeCloseTo(nameAge, 6);
    }

    // The same rule makes a branch stale once both dates are old: a real
    // capture whose name date and tip are both weeks old.
    const old = captured('codetracer-agent-evals');
    expect(classify(old.repo, old.facts, old.nowMs).phase).toBe('stale-stabilising');

    // And a branch whose name carries no date falls back to its tip alone.
    const undated = clone(captured('nim-shm-queue'));
    undated.facts.a2d.nodes[0].name = 'agents-to-dev-nightly';
    expect(classify(undated.repo, undated.facts, undated.nowMs).phase).toBe('stale-stabilising');
  });

  it('an open pull request on a branch contained in dev keeps it unlanded', () => {
    // Real capture: io-mon's agents-to-dev-2026-11-04 is contained in dev and
    // its pull request #58 is MERGED, so it has landed and Step 5 is owed.
    const c = captured('io-mon');
    const name = 'agents-to-dev-2026-11-04';
    const branch = c.facts.a2d.nodes.find((b: any) => b.name === name);
    expect(branch.toDev.behindBy).toBe(0);
    const before = classify(c.repo, c.facts, c.nowMs);
    expect(before.phase).toBe('step5-owed');
    expect(before.branches.find((b: any) => b.name === name).landed).toBe(true);

    // The same facts with that pull request still open: the branch is unlanded
    // by the guide's definition even though dev contains its tip.
    const facts = clone(c.facts);
    const pr = facts.prs.nodes.find((p: any) => p.headRefName === name);
    pr.state = 'OPEN';
    const after = classify(c.repo, facts, c.nowMs);
    log(`io-mon with PR #${pr.number} OPEN: ${after.phase}`);
    expect(after.branches.find((b: any) => b.name === name).landed).toBe(false);
    expect(after.stabilisation).toBe(name);
    expect(after.pr.number).toBe(pr.number);
    expect(['pr-pending', 'pr-red', 'pr-green']).toContain(after.phase);
  });

  it('a repository with agents == dev is in-sync with no branch listed', () => {
    for (const repo of [
      'codetracer-native-test-programs',
      'codetracer-test-mirror',
      'nim-faststreams',
    ]) {
      const c = captured(repo);
      expect(c.facts.dev.compare).toEqual({ aheadBy: 0, behindBy: 0 });
      const row = classify(repo, c.facts, c.nowMs);
      log(`${repo}: ${row.phase} branches=${row.branches.length}`);
      expect(row.phase).toBe('in-sync');
      expect(row.branches).toEqual([]);
      expect(row.stabilisation).toBeNull();
      expect(row.pr).toBeNull();
    }
  });

  it('the newest of several pull requests from one branch is its pull request', () => {
    // promotion-status keeps the OLDEST (a dict over a newest-first list).
    // metacraft-github-actions really has four pull requests from one head;
    // reuse its nodes with that head renamed to an unlanded branch.
    const c = clone(captured('metacraft-github-actions'));
    const head = 'agents-to-dev-2026-10-29';
    const prs = c.facts.prs.nodes.filter((p: any) => p.headRefName === head);
    expect(prs.length).toBeGreaterThan(1);
    prs[0].state = 'OPEN';
    for (const p of prs.slice(1)) p.state = 'CLOSED';
    c.facts.a2d.nodes.push({
      name: head,
      target: { oid: 'f'.repeat(40), committedDate: '2026-10-29T00:00:00Z' },
      toDev: { behindBy: 1 },
    });
    const row = classify(c.repo, c.facts, c.nowMs);
    log(`${c.repo}: ${row.phase} pr #${row.pr?.number}`);
    expect(row.pr.number).toBe(prs[0].number);
    expect(row.phase).not.toBe('pr-closed-unmerged');
  });

  it('reads dates in branch names as the guide writes them', () => {
    expect(nameDate('agents-to-dev-2026-11-04')).toBe('2026-11-04T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-11-04-nix-diff')).toBe('2026-11-04T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-10-20b')).toBe('2026-10-20T00:00:00Z');
    expect(nameDate('agents-to-dev-2026-02-30')).toBeNull();
    expect(nameDate('agents-to-dev-nightly')).toBeNull();
    expect(nameDate('feature/agents-to-dev-2026-11-04')).toBeNull();
    expect(hoursSince(null, 0)).toBe(Infinity);
    expect(hoursSince('not a date', 0)).toBe(Infinity);
  });

  it('orders rows by urgency as promotion-status prints them', () => {
    const rows = [...CAPTURES.values()].map(c => classify(c.repo, c.facts, c.nowMs));
    const ordered = byUrgency(rows).map(phaseOrReason);
    const rank = [...PHASES, 'no-agents-branch', 'unknown'];
    for (let i = 1; i < ordered.length; i++) {
      expect(rank.indexOf(ordered[i]!)).toBeGreaterThanOrEqual(rank.indexOf(ordered[i - 1]!));
    }
    expect(ordered[0]).toBe('anomaly-several-open');
    expect(ordered.at(-1)).toBe('unknown');
  });
});

// ---- the GitHub GraphQL reader ----------------------------------------------

const TOKEN = 'ghp_promotion_monitor_test_token';

interface Request {
  url: string;
  authorization: string | undefined;
  repos: string[];
}

/**
 * A `fetch` that answers from the recorded capture. A request for exactly a
 * recorded batch gets that batch's body byte for byte; any other set of
 * repositories (a halved batch) gets their recorded nodes and errors re-aliased.
 * `badGatewayAbove` makes it answer 502 to any query for more repositories.
 */
function replayFetch(opts: { badGatewayAbove?: number; status?: number } = {}) {
  const requests: Request[] = [];
  const fetch = async (url: string, init: any) => {
    const body = JSON.parse(init.body);
    const repos: string[] = [];
    for (let j = 0; `n${j}` in body.variables; j++) {
      const owner = body.variables[`o${j}`];
      repos.push(
        owner === 'metacraft-labs'
          ? body.variables[`n${j}`]
          : `${owner}/${body.variables[`n${j}`]}`,
      );
    }
    requests.push({ url, authorization: init.headers.Authorization, repos });
    log(`POST ${url} ${repos.length} repos: ${repos.join(' ')}`);
    const answer = (status: number, text: string) => ({
      status,
      ok: status >= 200 && status < 300,
      text: async () => text,
    });
    if (opts.status) return answer(opts.status, '{"message":"Bad credentials"}');
    if (opts.badGatewayAbove !== undefined && repos.length > opts.badGatewayAbove) {
      return answer(502, '<html><body>502 Bad Gateway</body></html>');
    }
    const whole = INDEX.batches.find(b => b.repos.join(' ') === repos.join(' '));
    if (whole) return answer(200, BATCH_TEXT.get(whole.file)!);
    const data: Record<string, any> = {};
    const errors: any[] = [];
    repos.forEach((repo, j) => {
      const c = captured(repo);
      data[`r${j}`] = c.facts;
      for (const e of c.errors) errors.push({ ...e, path: [`r${j}`, ...e.path.slice(1)] });
    });
    return answer(200, JSON.stringify(errors.length ? { data, errors } : { data }));
  };
  return { fetch: fetch as unknown as typeof globalThis.fetch, requests };
}

describe('promotion-monitor GitHub GraphQL reader', () => {
  it('reads a recorded batch in one query and sends the token only as authorization', async () => {
    const batch = INDEX.batches[2]!;
    expect(batch.repos).toHaveLength(DEFAULT_BATCH);
    const { fetch, requests } = replayFetch();
    const reader = createGithubReader({ token: TOKEN, fetch });
    const out = await reader.fetchRepos(batch.repos);

    expect(requests).toHaveLength(1);
    expect(requests[0]!.url).toBe('https://api.github.com/graphql');
    expect(requests[0]!.authorization).toBe(`bearer ${TOKEN}`);
    expect([...out.keys()]).toEqual(batch.repos);
    for (const repo of batch.repos) expect(out.get(repo)!.facts).toEqual(captured(repo).facts);
    expect(JSON.stringify([...out.values()])).not.toContain(TOKEN);
  });

  it('halves its batch on HTTP 502 and reads every repository', async () => {
    const repos = INDEX.batches[3]!.repos;
    const { fetch, requests } = replayFetch({ badGatewayAbove: 2 });
    const out = await createGithubReader({ token: TOKEN, fetch }).fetchRepos(repos);

    // 8 -> 502, 4 -> 502, then batches of 2 to the end: the halved size sticks.
    expect(requests.map(r => r.repos.length)).toEqual([8, 4, 2, 2, 2, 2]);
    expect([...out.keys()]).toEqual(repos);
    for (const repo of repos) {
      expect(out.get(repo)!.facts).toEqual(captured(repo).facts);
      expect(out.get(repo)!.errors).toEqual([]);
    }
  });

  it('gives a repository no facts when even a query for it alone answers 502', async () => {
    const repos = INDEX.batches[4]!.repos.slice(0, 3);
    const { fetch, requests } = replayFetch({ badGatewayAbove: 0 });
    const out = await createGithubReader({ token: TOKEN, fetch, batch: 4 }).fetchRepos(repos);
    expect(requests.map(r => r.repos.length)).toEqual([3, 2, 1, 1, 1]);
    for (const repo of repos) {
      expect(out.get(repo)).toEqual({ facts: null, errors: ['GitHub GraphQL answered HTTP 502'] });
    }
  });

  it('reports what GitHub could not resolve, per repository', async () => {
    // Recorded: metacraft-labs/agent-harbor did not resolve (NOT_FOUND), and
    // three repositories have no `agents` branch.
    const { fetch } = replayFetch();
    const repos = ['agent-harbor', 'codetracer-flame-server', 'nim-faststreams'];
    const rows = await collectRows(createGithubReader({ token: TOKEN, fetch }), repos, 0);
    const byRepo = new Map(rows.map(r => [r.repo, r]));
    expect(byRepo.get('agent-harbor')).toMatchObject({ phase: null, unclassified: 'unknown' });
    expect(byRepo.get('agent-harbor')!.errors[0]).toMatch(/Could not resolve to a Repository/);
    expect(byRepo.get('codetracer-flame-server')).toMatchObject({
      unclassified: 'no-agents-branch',
    });
    expect(byRepo.get('codetracer-flame-server')!.errors[0]).toMatch(/head ref 'agents'/);
    expect(byRepo.get('nim-faststreams')).toMatchObject({ phase: 'in-sync', errors: [] });
  });

  it('fails on any other HTTP error without retrying', async () => {
    const { fetch, requests } = replayFetch({ status: 401 });
    const reader = createGithubReader({ token: TOKEN, fetch });
    const err = await reader.fetchRepos(['nim-faststreams']).catch(e => e);
    expect(err).toBeInstanceOf(GithubGraphqlError);
    expect(err.status).toBe(401);
    expect(String(err.message)).not.toContain(TOKEN);
    expect(requests).toHaveLength(1);
  });

  it('passes repository names as variables, never as query text', () => {
    const { query, variables } = buildQuery(['nim-pty', 'acme/x"){evil}']);
    expect(query).not.toContain('nim-pty');
    expect(query).not.toContain('evil');
    expect(variables).toEqual({ o0: 'metacraft-labs', n0: 'nim-pty', o1: 'acme', n1: 'x"){evil}' });
    expect(() => buildQuery(['a/b/c'])).toThrow(/invalid repository/);
    expect(() => createGithubReader({ token: '' })).toThrow(/github_token/);
  });

  it('declares its egress and token in the plugin manifest', () => {
    const manifest = readJson(join(referencePluginsDir(), 'promotion-monitor', 'ah-plugin.json'));
    expect(manifest.experimental).toBe(true);
    // PMON-M3 (operator decision of 2026-11-22): owning sessions come from the
    // dedicated `sessions.read` capability, declared explicitly.
    expect(manifest.capabilities).toEqual({
      network: ['api.github.com'],
      secrets: ['github_token'],
      sessions: ['read'],
    });
    expect(manifest.consumes).toBeUndefined();
  });
});
