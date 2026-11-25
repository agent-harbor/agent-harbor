// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-M3 (milestones/2026-11-04-Promotion-Monitor.milestones.org): the
 * promotion monitor raises an inbox item for each repository that needs
 * someone and resolves it when its condition clears.
 *
 * The real `activate` runs with the real forge reader (`forge-reader.mjs`)
 * over the host's recorded `core:github` (`src/core-services.ts`, protocol
 * 1.4), which answers from the 2026-11-04 capture, edited by the synthetic deltas of
 * `fixtures/promotion-monitor/derived/inbox-deltas.json` (README.md says how
 * each was built), at the capture's clock. Its `upsertInbox` / `retractInbox`
 * calls are recorded and applied to the host's own `InboxModel` (`src/inbox.ts`),
 * so what is asserted is what the dashboard inbox would hold. Timers are
 * injected, so no real wait and no network call is made.
 *
 * Covered: each of the four session-free conditions raises exactly one item
 * that opens the pull request (or the page showing the condition); a cleared
 * condition retracts that item by its id; a healthy campaign raises none; the
 * `pr-red-quiet` option decides pr-red after the head's last push and applies
 * live; a failed read keeps the items. Owning sessions: the plugin reads them
 * through the `sessions.read` capability's `ctx.sessions.list` (protocol 1.3,
 * the operator's decision of 2026-11-22), which the recording context answers
 * as the host would; the join (`sessions.mjs`) is tested as a pure function
 * and through `activate`; with sessions read, a stale branch no session owns
 * and an owning session awaiting input raise their items; a failed sessions
 * read keeps the rows and the owner-dependent items held; a host with no
 * session source (`unavailable`) or one that predates the capability shows
 * owners as not read.
 */

import { appendFileSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { parseOptionDecls, resolvePluginOptions } from '../src/plugin-options.js';
import { InboxModel } from '../src/inbox.js';
import { activate } from '../plugins/promotion-monitor/index.mjs';
import { createForgeReader } from '../plugins/promotion-monitor/forge-reader.mjs';
import { recordedClockMs } from '../plugins/promotion-monitor/fixture-reader.mjs';
import { type CapturedRepo, loadCapture, recordedCoreGithub } from '../src/core-services.js';
import { classify } from '../plugins/promotion-monitor/phases.mjs';
import { panelState, withSessions } from '../plugins/promotion-monitor/panel-state.mjs';
import {
  INBOX_CONTRIBUTION_ID,
  inboxChanges,
  inboxItems,
} from '../plugins/promotion-monitor/inbox-items.mjs';
import { joinSessions, sessionsByDescription } from '../plugins/promotion-monitor/sessions.mjs';
import { brokeredForge, referencePluginsDir } from './helpers.js';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-promotion-monitor-inbox-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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
const RECORDING = { repos: loadCapture(join(FIXTURES, 'captured-2026-11-04', 'index.json')) };
const CLOCK = recordedClockMs({ AH_PLUGIN_HTTP_FIXTURES: join(FIXTURES, 'live') })!;

type Edit = { op: 'set' | 'remove'; path: (string | number)[]; value?: unknown };
const DELTAS = (
  JSON.parse(readFileSync(join(FIXTURES, 'derived', 'inbox-deltas.json'), 'utf8')) as {
    clock: string;
    deltas: Record<string, { repo: string; edits: Edit[] }>;
  }
).deltas;

const MANIFEST = JSON.parse(
  readFileSync(join(referencePluginsDir(), 'promotion-monitor', 'ah-plugin.json'), 'utf8'),
) as Record<string, unknown>;

/** Options as the host resolves them for the monitor's manifest. */
function resolved(configured: Record<string, unknown>): Record<string, unknown> {
  const { decls, errors } = parseOptionDecls('promotion-monitor', MANIFEST);
  expect(errors).toEqual([]);
  return resolvePluginOptions('promotion-monitor', decls, configured, 'tenant:t1').options;
}

/** Apply one delta edit to a repository node in place. */
function applyEdit(node: unknown, edit: Edit): void {
  let at = node as Record<string | number, unknown>;
  for (const step of edit.path.slice(0, -1)) {
    at = at[step] as Record<string | number, unknown>;
    expect(at, `path ${edit.path.join('.')}`).toBeTypeOf('object');
  }
  const last = edit.path[edit.path.length - 1]!;
  if (edit.op === 'remove') {
    expect(Array.isArray(at)).toBe(true);
    (at as unknown as unknown[]).splice(last as number, 1);
  } else {
    at[last] = edit.value;
  }
}

/** The captured node of `repo` (in metacraft-labs), deep-copied, with the named deltas applied in order. */
function nodeOf(repo: string, ...deltas: string[]): unknown {
  const hit = RECORDING.repos.get(`metacraft-labs/${repo}`);
  expect(hit, repo).toBeDefined();
  const node = structuredClone(hit!.node) as unknown;
  for (const name of deltas) {
    const delta = DELTAS[name];
    expect(delta, name).toBeDefined();
    expect(delta!.repo).toBe(repo);
    for (const edit of delta!.edits) applyEdit(node, edit);
  }
  return node;
}

/** The phase of `repo` with deltas, as the plugin computes it. */
function phaseOf(repo: string, ...deltas: string[]) {
  return classify(repo, nodeOf(repo, ...deltas), CLOCK);
}

// Repositories that need nobody, one per calm phase (the capture's own phases,
// plus pr-green from its delta).
const HEALTHY: Record<string, string[]> = {
  'codetracer-test-mirror': [], // in-sync
  DemoVideoStudio: [], // to-promote
  GuiAssert: [], // stabilising
  'reprobuild-test-adapters': [], // pr-pending
  'nim-everywhere': ['pr-green'],
};

// ---- the plugin under a recording context ------------------------------------

type Op =
  | { op: 'upsert'; id: string; item: Record<string, unknown> }
  | { op: 'retract'; id: string };

/**
 * Activate the monitor over a campaign: repository -> the deltas its node
 * carries. Returns handles to change a node, poll, change options, and read
 * what the inbox holds.
 */
async function startMonitor(
  campaign: Record<string, string[]>,
  extraOptions: Record<string, unknown> = {},
  seams: { sessions?: (query: unknown) => Promise<unknown[]> } = {},
) {
  const repos = new Map<string, CapturedRepo>();
  const setNode = (repo: string, deltas: string[]) =>
    repos.set(`metacraft-labs/${repo}`, { node: nodeOf(repo, ...deltas), errors: [] });
  for (const [repo, deltas] of Object.entries(campaign)) setNode(repo, deltas);
  // The monitor's reader over the broker, the provider the host's recorded
  // `core:github` over the edited nodes.
  const real = createForgeReader(brokeredForge(recordedCoreGithub(repos)));
  let reads = 0;
  let failNext = false;
  const reader = {
    fetchRepos: async (list: string[]) => {
      reads++;
      if (failNext) {
        failNext = false;
        throw new Error('GitHub GraphQL answered HTTP 500');
      }
      return real.fetchRepos(list);
    },
  };

  const web: string[] = [];
  const ops: Op[] = [];
  const model = new InboxModel();
  let optionsHandler: ((o: Record<string, unknown>) => void) | undefined;
  const timers = new Map<number, () => void>();
  let nextTimer = 1;
  // The `sessions.read` capability's API, as the host offers it to a granted
  // worker (protocol 1.3): every query is recorded.
  const sessionQueries: unknown[] = [];
  const sessionsApi = seams.sessions
    ? {
        sessions: {
          list: (query: unknown) => {
            sessionQueries.push(query);
            return seams.sessions!(query);
          },
        },
      }
    : {};
  const ctx = {
    ...sessionsApi,
    pluginId: 'promotion-monitor',
    options: resolved({ repos: Object.keys(campaign), ...extraOptions }),
    registerPanel: (p: { id: string }) => `promotion-monitor:${p.id}`,
    pushWebFrame: (_id: string, html: string) => web.push(html),
    pushTuiFrame: () => {},
    onEvent: () => {},
    onOptionsChanged: (h: (o: Record<string, unknown>) => void) => {
      optionsHandler = h;
    },
    upsertInbox: (contributionId: string, item: Record<string, unknown>) => {
      expect(contributionId).toBe(INBOX_CONTRIBUTION_ID);
      ops.push({ op: 'upsert', id: String(item['id']), item });
      model.upsert(contributionId, item as never);
    },
    retractInbox: (contributionId: string, itemId: string) => {
      expect(contributionId).toBe(INBOX_CONTRIBUTION_ID);
      ops.push({ op: 'retract', id: itemId });
      model.retract(contributionId, itemId);
    },
  };
  await activate(ctx, {
    reader,
    now: () => CLOCK,
    setTimer: (fn: () => void) => {
      const id = nextTimer++;
      timers.set(id, fn);
      return id;
    },
    clearTimer: (id: unknown) => {
      timers.delete(id as number);
    },
  } as never);

  /** Wait until the frame count passes `n` (a read ends with a frame). */
  const framesPast = async (n: number) => {
    for (let i = 0; i < 200 && web.length <= n; i++) await new Promise(r => setTimeout(r, 0));
    expect(web.length, 'a frame after the read').toBeGreaterThan(n);
  };

  return {
    ops,
    web,
    model,
    sessionQueries,
    reads: () => reads,
    failNextRead: () => {
      failNext = true;
    },
    setNode,
    /** The armed poll fires, as its interval running out would; resolves after the read. */
    poll: async () => {
      expect(timers.size).toBe(1);
      const [[id, fn]] = [...timers.entries()] as [[number, () => void]];
      timers.delete(id);
      const before = web.length;
      fn();
      await framesPast(before);
    },
    changeOptions: async (configured: Record<string, unknown>, expectRead: boolean) => {
      const next = resolved(configured);
      ctx.options = next;
      const before = web.length;
      optionsHandler!(next);
      if (expectRead) await framesPast(before);
    },
    /** The cards the host inbox shows: id -> the open action's href. */
    cards: () => Object.fromEntries(model.rendered().map(c => [c.itemId, c.actions[0]?.href])),
    lastFrame: () => web[web.length - 1]!,
  };
}

const PR = (repo: string, n: number) => `https://github.com/metacraft-labs/${repo}/pull/${n}`;

// The four conditions that need no session, with the delta that clears each.
const CONDITIONS = [
  {
    condition: 'anomaly-several-open',
    repo: 'nixos-modules',
    deltas: [] as string[],
    href: 'https://github.com/metacraft-labs/nixos-modules/branches/all?query=agents-to-dev-',
    clear: ['anomaly-one-retired'],
    clearedPhase: 'pr-pending',
  },
  {
    condition: 'step5-owed',
    repo: 'io-mon',
    deltas: [] as string[],
    href: 'https://github.com/metacraft-labs/io-mon/compare/agents...dev',
    clear: ['step5-merged-back'],
    clearedPhase: 'in-sync',
  },
  {
    condition: 'pr-closed-unmerged',
    repo: 'nim-libvterm',
    deltas: ['pr-closed-unmerged'],
    href: PR('nim-libvterm', 12),
    clear: ['pr-closed-unmerged', 'pr-closed-branch-retired'],
    clearedPhase: 'to-promote',
  },
  {
    condition: 'pr-red',
    repo: 'codetracer-launcher',
    deltas: ['pr-red-quiet'],
    href: PR('codetracer-launcher', 13),
    clear: ['pr-red-quiet', 'pr-red-turns-green'],
    clearedPhase: 'pr-green',
  },
];

// ---- inbox items --------------------------------------------------------------

describe('promotion-monitor inbox items', () => {
  it('the fixtures put each repository in the phase the test means', () => {
    for (const c of CONDITIONS) {
      expect(phaseOf(c.repo, ...c.deltas).phase, c.repo).toBe(c.condition);
      expect(phaseOf(c.repo, ...c.clear).phase, `${c.repo} cleared`).toBe(c.clearedPhase);
    }
    for (const [repo, deltas] of Object.entries(HEALTHY)) {
      expect(['in-sync', 'to-promote', 'stabilising', 'pr-pending', 'pr-green']).toContain(
        phaseOf(repo, ...deltas).phase,
      );
    }
    expect(phaseOf('codetracer-launcher', 'pr-red-fix-just-pushed').phase).toBe('pr-red');
    expect(phaseOf('aztec-avm-runtime').phase).toBe('stale-stabilising');
  });

  for (const c of CONDITIONS) {
    it(`${c.condition} raises exactly one item, which opens ${c.href.includes('/pull/') ? 'the pull request' : 'the page showing it'}`, async () => {
      const m = await startMonitor({ ...HEALTHY, [c.repo]: c.deltas });
      log(JSON.stringify(m.ops, null, 1));
      expect(m.ops).toHaveLength(1);
      const [op] = m.ops;
      expect(op).toMatchObject({ op: 'upsert', id: `${c.condition}:${c.repo}` });
      const item = (op as { item: Record<string, unknown> }).item;
      expect(item).toMatchObject({
        kind: `promotion.${c.condition}`,
        state: 'pending',
        actions: [{ id: 'open', kind: 'open', href: c.href }],
      });
      expect(String(item['title'])).toMatch(new RegExp(`^${c.repo}: `));
      // What the dashboard inbox shows: that one card, attributed to the plugin.
      expect(m.cards()).toEqual({ [`${c.condition}:${c.repo}`]: c.href });
      expect(m.model.rendered()[0]!.source).toBe('promotion-monitor');
      // A refresh that changes nothing sends nothing again.
      await m.poll();
      expect(m.ops).toHaveLength(1);
    });

    it(`${c.condition} resolves itself when the condition clears`, async () => {
      const m = await startMonitor({ ...HEALTHY, [c.repo]: c.deltas });
      expect(m.cards()).toEqual({ [`${c.condition}:${c.repo}`]: c.href });
      m.setNode(c.repo, c.clear);
      await m.poll();
      log(JSON.stringify(m.ops, null, 1));
      expect(m.lastFrame()).toContain(`data-repo="${c.repo}" data-phase="${c.clearedPhase}"`);
      expect(m.ops.slice(1)).toEqual([{ op: 'retract', id: `${c.condition}:${c.repo}` }]);
      expect(m.cards()).toEqual({});
      // And it comes back, under the same id, when the condition returns.
      m.setNode(c.repo, c.deltas);
      await m.poll();
      expect(m.ops.slice(2)).toMatchObject([{ op: 'upsert', id: `${c.condition}:${c.repo}` }]);
    });
  }

  it('a healthy campaign raises none', async () => {
    // Calm phases, a red pull request whose fix was pushed 20 minutes ago, and
    // a stale stabilisation branch. Owning sessions are not read (there is no
    // sessions source), so "no owning session" is unknown, not absent, and the
    // stale branch raises nothing either.
    const m = await startMonitor({
      ...HEALTHY,
      'codetracer-launcher': ['pr-red-fix-just-pushed'],
      'aztec-avm-runtime': [],
    });
    const frame = m.lastFrame();
    expect(frame).toContain('data-repo="codetracer-launcher" data-phase="pr-red"');
    expect(frame).toContain('data-repo="aztec-avm-runtime" data-phase="stale-stabilising"');
    expect(frame).toContain('title="Owning sessions are not read yet">—</span>');
    await m.poll();
    expect(m.ops).toEqual([]);
    expect(m.cards()).toEqual({});
    // Not vacuous: the same stale row with sessions read and no owner raises
    // its item, and the red row raises once its quiet time is shorter.
    const rows = [
      phaseOf('aztec-avm-runtime'),
      phaseOf('codetracer-launcher', 'pr-red-fix-just-pushed'),
    ];
    expect(inboxItems(panelState({ rows, sessionsKnown: false })).map(i => i.id)).toEqual([]);
    expect(inboxItems(panelState({ rows, sessionsKnown: true })).map(i => i.id)).toEqual([
      'stale-stabilising:aztec-avm-runtime',
    ]);
    expect(
      inboxItems(panelState({ rows, sessionsKnown: false }), { redQuietHours: 0.25 }).map(
        i => i.id,
      ),
    ).toEqual(['pr-red:codetracer-launcher']);
  });

  it('pr-red waits for pr-red-quiet after the last push, and the option applies live', async () => {
    // The fix was pushed 20 minutes before the clock and its checks failed.
    const m = await startMonitor({ 'codetracer-launcher': ['pr-red-fix-just-pushed'] });
    expect(m.lastFrame()).toContain('data-repo="codetracer-launcher" data-phase="pr-red"');
    expect(m.ops).toEqual([]); // default 6h
    const reads = m.reads();
    await m.changeOptions({ repos: ['codetracer-launcher'], 'pr-red-quiet': '10m' }, false);
    expect(m.reads()).toBe(reads); // decided over the rows already read
    expect(m.ops).toHaveLength(1);
    expect(m.ops[0]).toMatchObject({
      op: 'upsert',
      id: 'pr-red:codetracer-launcher',
      item: {
        title: 'codetracer-launcher: PR #13 checks are red, no push for 20 min',
        actions: [{ href: PR('codetracer-launcher', 13) }],
      },
    });
    await m.changeOptions({ repos: ['codetracer-launcher'], 'pr-red-quiet': '1h' }, false);
    expect(m.ops.slice(1)).toEqual([{ op: 'retract', id: 'pr-red:codetracer-launcher' }]);
    expect(m.cards()).toEqual({});
    // The next read uses the new quiet time too.
    await m.poll();
    expect(m.ops).toHaveLength(2);
  });

  it('the quiet time is the pull request head commit time, the branch age only when it is absent', () => {
    const quiet = (deltas: string[]) =>
      phaseOf('codetracer-launcher', ...deltas).pr!.quietHours as number | null;
    // The capture predates the field: no head date, so null, and the item
    // falls back to the branch age (9 days).
    expect(quiet([])).toBeNull();
    const red = (deltas: string[]) =>
      inboxItems(panelState({ rows: [phaseOf('codetracer-launcher', ...deltas)] })).map(
        i => i.title,
      );
    expect(red([])).toEqual(['codetracer-launcher: PR #13 checks are red, no push for 9 d']);
    expect(quiet(['pr-red-quiet'])).toBeCloseTo(
      (CLOCK - Date.parse('2026-10-26T22:22:20Z')) / 3.6e6,
      6,
    );
    // Only the head moved (the branch listing keeps its old tip): the head decides.
    expect(quiet(['pr-red-head-only-fresh'])).toBeCloseTo(1 / 3, 6);
    expect(red(['pr-red-head-only-fresh'])).toEqual([]);
    // A branch cut today from an older head was pushed today: its name date bounds it.
    const cut = classify(
      'nim-libvterm',
      (() => {
        const n = nodeOf('nim-libvterm') as any;
        n.prs.nodes[0].commits.nodes[0].commit.committedDate = '2026-10-31T09:00:00Z';
        return n;
      })(),
      CLOCK,
    );
    expect(cut.pr!.quietHours).toBeCloseTo((CLOCK - Date.parse('2026-11-04T00:00:00Z')) / 3.6e6, 6);
  });

  it('a failed read keeps the items; no repositories left retracts them', async () => {
    const m = await startMonitor({ 'codetracer-launcher': ['pr-red-quiet'], 'io-mon': [] });
    expect(Object.keys(m.cards()).sort()).toEqual([
      'pr-red:codetracer-launcher',
      'step5-owed:io-mon',
    ]);
    m.failNextRead();
    await m.poll();
    expect(m.lastFrame()).toContain('Reading GitHub failed');
    expect(m.ops).toHaveLength(2); // nothing retracted: the conditions were not seen to clear
    await m.changeOptions({}, false);
    expect(m.lastFrame()).toContain('No repositories configured.');
    expect(m.ops.slice(2).map(o => o.op)).toEqual(['retract', 'retract']);
    expect(m.cards()).toEqual({});
  });

  it('inboxChanges: upserts new or changed items, retracts cleared ones', () => {
    const a = { id: 'a', title: 'A' } as never;
    const b = { id: 'b', title: 'B' } as never;
    const first = inboxChanges(new Map(), [a, b]);
    expect(first.upserts).toEqual([a, b]);
    expect(first.retracts).toEqual([]);
    const second = inboxChanges(first.held, [{ id: 'a', title: 'A2' } as never]);
    expect(second.upserts).toEqual([{ id: 'a', title: 'A2' }]);
    expect(second.retracts).toEqual(['b']);
    expect(inboxChanges(second.held, [{ id: 'a', title: 'A2' } as never])).toMatchObject({
      upserts: [],
      retracts: [],
    });
  });
});

// ---- owning sessions ------------------------------------------------------------

const HOUR = 3_600_000;
const iso = (hoursAgo: number) => new Date(CLOCK - hoursAgo * HOUR).toISOString();

describe('promotion-monitor owning sessions (sessions.read)', () => {
  it('the most recently updated running session owns a description, ties by id', () => {
    const owners = sessionsByDescription([
      { id: 'old-0000', description: 'w@m', status: 'running', updatedAt: iso(5) },
      { id: 'new-zzzz', description: 'w@m', status: 'running', updatedAt: iso(1) },
      { id: 'new-aaaa', description: 'w@m', status: 'running', updatedAt: iso(1) },
      { id: 'newest-done', description: 'w@m', status: 'completed', updatedAt: iso(0) },
      { id: 'undated', description: 'w@m', status: 'running' },
      { id: 'nodesc', description: null, status: 'running', updatedAt: iso(0) },
    ]);
    expect([...owners.keys()]).toEqual(['w@m']);
    expect(owners.get('w@m')!.id).toBe('new-aaaa');
    // The order the server lists them in does not matter.
    const reversed = sessionsByDescription([
      { id: 'new-zzzz', description: 'w@m', updatedAt: iso(1) },
      { id: 'new-aaaa', description: 'w@m', updatedAt: iso(1) },
      { id: 'old-0000', description: 'w@m', updatedAt: iso(5) },
    ]);
    expect(reversed.get('w@m')!.id).toBe('new-aaaa');
  });

  it('joins repositories through the campaign map with full ids and unrounded idle hours', () => {
    const id = '0f9d2c1e-7a1b-4c55-9e0a-5b1c2d3e4f60';
    const joined = joinSessions(
      {
        'b-window@promotions': ['metacraft-labs/GuiAssert', 'metacraft-labs/io-mon'],
        'a-window@promotions': ['metacraft-labs/io-mon', 'metacraft-labs/nim-pty'],
        'z-gone@promotions': ['metacraft-labs/nim-pty', 'metacraft-labs/runquota'],
        'y-gone@promotions': ['metacraft-labs/runquota'],
      },
      [
        {
          id,
          description: 'b-window@promotions',
          status: 'running',
          awaitingInput: true,
          updatedAt: iso(9.04),
          host: 'h1',
        },
        { id: 'a-id', description: 'a-window@promotions', status: 'running', updatedAt: iso(0.5) },
      ],
      CLOCK,
    );
    expect(joined.get('metacraft-labs/GuiAssert')).toEqual({
      window: 'b-window@promotions',
      host: 'h1',
      id,
      awaitingInput: true,
      idleHours: expect.closeTo(9.04, 9),
    });
    // Under two running descriptions: the first in code-unit order.
    expect(joined.get('metacraft-labs/io-mon')!.window).toBe('a-window@promotions');
    // Under one running and one not: the running one, though it sorts later.
    expect(joined.get('metacraft-labs/nim-pty')!.window).toBe('a-window@promotions');
    // Under none running: the first description, with no session.
    expect(joined.get('metacraft-labs/runquota')).toEqual({
      window: 'y-gone@promotions',
      host: null,
      id: null,
    });
    // A row named bare finds its owner/name entry; a repository no campaign names has none.
    const rows = withSessions(
      [
        { repo: 'GuiAssert', phase: 'stabilising' },
        { repo: 'other', phase: 'in-sync' },
      ],
      joined,
    );
    expect(rows[0]!.session!.id).toBe(id);
    expect(rows[1]!.session).toBeNull();
  });

  it('on a host that predates sessions.read the Session column shows "—" and no owner-dependent item is raised', async () => {
    const m = await startMonitor(
      { GuiAssert: [], 'aztec-avm-runtime': [] },
      {
        campaigns: {
          'w@promotions': ['metacraft-labs/GuiAssert', 'metacraft-labs/aztec-avm-runtime'],
        },
      },
    );
    const frame = m.lastFrame();
    expect(frame.split('title="Owning sessions are not read yet">—</span>')).toHaveLength(3);
    expect(m.ops).toEqual([]);
  });

  it('with sessions read: rows name their session, awaiting input raises one item, "—" only before the read succeeds', async () => {
    const id = '7c1e0b7a-0000-4000-8000-00000000beef';
    const sessions = [
      {
        id,
        description: 'gui@promotions',
        status: 'running',
        awaitingInput: true,
        updatedAt: iso(9),
        host: 'h1',
      },
    ];
    let fail = true;
    const m = await startMonitor(
      { GuiAssert: [], 'aztec-avm-runtime': [] },
      {
        campaigns: {
          'gui@promotions': ['metacraft-labs/GuiAssert'],
          'stale@promotions': ['metacraft-labs/aztec-avm-runtime'],
        },
      },
      {
        sessions: async () => {
          if (fail) throw new Error('sessions unavailable');
          return sessions;
        },
      },
    );
    // The first read of sessions failed: unknown, not absent.
    expect(m.lastFrame()).toContain('Reading sessions failed: sessions unavailable.');
    expect(m.lastFrame()).toContain('title="Owning sessions are not read yet">—</span>');
    expect(m.ops).toEqual([]);
    fail = false;
    await m.poll();
    const frame = m.lastFrame();
    log(frame);
    expect(frame).not.toContain('Owning sessions are not read yet');
    expect(frame).toContain(`href="/tasks/${id}"`);
    expect(frame).toContain('awaiting input');
    expect(frame).toContain('(not on hub)'); // stale@promotions has no running session
    expect(Object.keys(m.cards()).sort()).toEqual([
      `awaiting-input:${id}`,
      'stale-stabilising:aztec-avm-runtime',
    ]);
    expect(m.cards()[`awaiting-input:${id}`]).toBe(`/tasks/${id}`);

    // The campaign map changes live: the stale repository moves under the
    // awaiting session, which now owns it, so its stale item resolves.
    await m.changeOptions(
      {
        repos: ['GuiAssert', 'aztec-avm-runtime'],
        campaigns: {
          'gui@promotions': ['metacraft-labs/GuiAssert', 'metacraft-labs/aztec-avm-runtime'],
        },
      },
      true,
    );
    expect(Object.keys(m.cards())).toEqual([`awaiting-input:${id}`]);
    expect(m.ops.at(-1)).toEqual({ op: 'retract', id: 'stale-stabilising:aztec-avm-runtime' });
  });

  it('reads the running sessions through ctx.sessions.list on every refresh', async () => {
    const m = await startMonitor(
      { GuiAssert: [] },
      { campaigns: { 'gui@promotions': ['metacraft-labs/GuiAssert'] } },
      { sessions: async () => [] },
    );
    expect(m.sessionQueries).toEqual([{ status: 'running' }]);
    await m.poll();
    expect(m.sessionQueries).toEqual([{ status: 'running' }, { status: 'running' }]);
    // Known and empty: the campaign's window is named, not on the hub.
    expect(m.lastFrame()).not.toContain('Owning sessions are not read yet');
    expect(m.lastFrame()).toContain('(not on hub)');
  });

  it('a failed sessions read keeps the rows and the owner-dependent items it holds', async () => {
    const id = '7c1e0b7a-0000-4000-8000-00000000cafe';
    let answer: () => Promise<unknown[]> = async () => [
      {
        id,
        description: 'gui@promotions',
        status: 'running',
        awaitingInput: true,
        updatedAt: iso(2),
      },
    ];
    const campaigns = {
      'gui@promotions': ['metacraft-labs/GuiAssert'],
      'stale@promotions': ['metacraft-labs/aztec-avm-runtime'],
    };
    const m = await startMonitor(
      { GuiAssert: [], 'aztec-avm-runtime': [] },
      { campaigns },
      { sessions: () => answer() },
    );
    const held = [`awaiting-input:${id}`, 'stale-stabilising:aztec-avm-runtime'];
    expect(Object.keys(m.cards()).sort()).toEqual(held);
    const opsBefore = m.ops.length;

    // The server refuses this time: owners are unknown, not absent.
    answer = async () => {
      throw Object.assign(new Error('reading the sessions failed'), { code: 'failed' });
    };
    await m.poll();
    const frame = m.lastFrame();
    log(frame);
    expect(frame).toContain('Reading sessions failed: reading the sessions failed.');
    expect(frame).toContain('data-repo="GuiAssert"');
    expect(frame).toContain('data-repo="aztec-avm-runtime" data-phase="stale-stabilising"');
    expect(frame.split('title="Owning sessions are not read yet">—</span>')).toHaveLength(3);
    // Nothing retracted, nothing re-sent.
    expect(m.ops).toHaveLength(opsBefore);
    expect(Object.keys(m.cards()).sort()).toEqual(held);

    // GitHub still decides what it can: the stale repository leaves the watch
    // list (its repos entry and its campaign), so its item clears, while the
    // awaiting session's stays.
    await m.changeOptions(
      { repos: ['GuiAssert'], campaigns: { 'gui@promotions': ['metacraft-labs/GuiAssert'] } },
      true,
    );
    expect(m.lastFrame()).not.toContain('aztec-avm-runtime');
    expect(m.ops.slice(opsBefore)).toEqual([
      { op: 'retract', id: 'stale-stabilising:aztec-avm-runtime' },
    ]);
    expect(Object.keys(m.cards())).toEqual([`awaiting-input:${id}`]);

    // Sessions read again: the session no longer awaits input, so its item clears.
    answer = async () => [
      {
        id,
        description: 'gui@promotions',
        status: 'running',
        awaitingInput: false,
        updatedAt: iso(0),
      },
    ];
    await m.poll();
    expect(m.ops.at(-1)).toEqual({ op: 'retract', id: `awaiting-input:${id}` });
    expect(m.cards()).toEqual({});
  });

  it('a host with no session source shows owners as not read, with no error', async () => {
    const m = await startMonitor(
      { GuiAssert: [], 'aztec-avm-runtime': [] },
      {
        campaigns: {
          'w@promotions': ['metacraft-labs/GuiAssert', 'metacraft-labs/aztec-avm-runtime'],
        },
      },
      {
        sessions: async () => {
          throw Object.assign(new Error('this plugin host has no session source'), {
            code: 'unavailable',
          });
        },
      },
    );
    const frame = m.lastFrame();
    expect(frame).not.toContain('Reading sessions failed');
    expect(frame.split('title="Owning sessions are not read yet">—</span>')).toHaveLength(3);
    expect(m.ops).toEqual([]);
  });
});
