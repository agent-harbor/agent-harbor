// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * PMON-P1 — the promotion monitor's panel state, its web and TUI renderers and
 * its inbox-item texts (milestones/2026-11-04-Promotion-Monitor.milestones.org).
 *
 * The main fixture is the operator's `promotion-status --json` snapshot of the
 * 2026-11-04 campaign (83 repositories), so the counts the tests expect are
 * computed from that file directly, not from the code under test. The phase
 * model's GraphQL captures (PMON-M1) show that a state also comes from
 * `classify` output.
 *
 * Each test writes its observations to its own log file under the system temp
 * directory and prints the path only when it fails.
 */

import { appendFileSync, readFileSync, statSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import { PHASES, classify } from '../plugins/promotion-monitor/phases.mjs';
import {
  PHASE_KEYS,
  fromPromotionStatus,
  panelState,
  phaseCounts,
  visibleRows,
  withFilter,
  withSessions,
} from '../plugins/promotion-monitor/panel-state.mjs';
import { renderWeb } from '../plugins/promotion-monitor/render-web.mjs';
import { WIDE_MIN_COLS, renderTui } from '../plugins/promotion-monitor/render-tui.mjs';
import { INBOX_CONTRIBUTION, inboxItems } from '../plugins/promotion-monitor/inbox-items.mjs';
import { activate } from '../plugins/promotion-monitor/index.mjs';
import { InboxModel } from '../src/inbox.js';

// ---- per-test log file ------------------------------------------------------

let logPath = '';
let failed = false;

function log(line: string): void {
  appendFileSync(logPath, `${line}\n`);
}

beforeEach(context => {
  logPath = join(
    tmpdir(),
    `ah-plugin-host-promotion-monitor-render-${context.task.name.replace(/\W+/g, '-')}-${process.pid}.log`,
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
const SNAPSHOT_TEXT = readFileSync(join(FIXTURES, 'promotion-status-2026-11-04.json'), 'utf8');
const REFRESHED_AT = '2026-11-04T21:17:00Z';

interface SnapshotRow {
  repo: string;
  phase: string;
  agentsAhead: number;
  devAhead: number;
  stabilisation: string | null;
  pr: { number: number; url: string; checks: string | null } | null;
  branches: { name: string; tipAgeHours: number; landed: boolean }[];
  session: { window: string; host: string; id: string | null } | null;
}

/** A fresh parse each time, so a test may edit its copy. */
function snapshot(): { server: string; repos: SnapshotRow[] } {
  return JSON.parse(SNAPSHOT_TEXT);
}

function realState() {
  return fromPromotionStatus(snapshot(), { refreshedAt: REFRESHED_AT });
}

/** The snapshot's own count per phase, straight from the file. */
function snapshotCounts(): Map<string, number> {
  const m = new Map<string, number>();
  for (const r of snapshot().repos) m.set(r.phase, (m.get(r.phase) ?? 0) + 1);
  return m;
}

/** The repositories of the rendered table, in document order. */
function renderedRepos(html: string): string[] {
  return [...html.matchAll(/<tr data-repo="([^"]*)"/g)].map(m => m[1]!);
}

// eslint-disable-next-line no-control-regex
const SGR = /\u001b\[([0-9;]*)m/g;

/** A frame's text with its SGR sequences removed. */
function plain(frame: string): string {
  return frame.replace(SGR, '');
}

// ---- the panel state --------------------------------------------------------

describe('promotion-monitor panel state', () => {
  it('a promotion-status snapshot becomes rows in urgency order', () => {
    const state = realState();
    const counts = snapshotCounts();
    log(`snapshot counts: ${JSON.stringify([...counts])}`);
    expect(state.rows).toHaveLength(83);
    expect(state.hubName).toBe('macbook-2012');
    expect(new Map(phaseCounts(state.rows).map(c => [c.key, c.count]))).toEqual(counts);
    // Nine phases are in the capture; pr-closed-unmerged is not.
    expect(counts.size).toBe(9);

    // promotion-status's order: by phase urgency, then by name in code units.
    const key = (r: { phase: string | null }) => PHASES.indexOf(r.phase!);
    for (let i = 1; i < state.rows.length; i++) {
      const a = state.rows[i - 1]!;
      const b = state.rows[i]!;
      expect(
        key(a) < key(b) || (key(a) === key(b) && a.repo < b.repo),
        `${a.repo} / ${b.repo}`,
      ).toBe(true);
    }
    expect(state.rows[0]!.repo).toBe('nixos-modules'); // the single anomaly
  });

  it('unclassified and unrecognised phases, and malformed snapshots', () => {
    const snap = snapshot();
    snap.repos[0]!.phase = 'unknown';
    snap.repos[1]!.phase = 'no-agents-branch';
    snap.repos[2]!.phase = 'pr-teal';
    const rows = fromPromotionStatus(snap).rows;
    const byRepo = new Map(rows.map(r => [r.repo, r]));
    expect(byRepo.get(snap.repos[0]!.repo)).toMatchObject({ phase: null, unclassified: 'unknown' });
    expect(byRepo.get(snap.repos[1]!.repo)).toMatchObject({
      phase: null,
      unclassified: 'no-agents-branch',
    });
    expect(byRepo.get(snap.repos[2]!.repo)?.errors?.[0]).toContain('pr-teal');
    // Unclassified rows sort last.
    expect(rows.slice(-3).every(r => r.phase === null)).toBe(true);

    expect(() => fromPromotionStatus({ server: 'x' })).toThrow(/repos/);
    expect(() => fromPromotionStatus({ repos: [{ phase: 'in-sync' }] })).toThrow(/row 0/);
    expect(() => panelState({ status: 'busy' as never })).toThrow(/status/);
  });

  it('a state also comes from classify output (the derived pr-closed-unmerged fixture)', () => {
    const d = JSON.parse(
      readFileSync(join(FIXTURES, 'derived', 'pr-closed-unmerged.json'), 'utf8'),
    );
    const row = classify(d.repo, d.response.data.r0, Date.parse(d.capturedAt));
    const state = panelState({
      rows: withSessions([row], new Map([[d.repo, { window: 'w@m', host: 'h', id: null }]])),
    });
    log(JSON.stringify(state.rows[0]));
    expect(state.rows[0]!.phase).toBe('pr-closed-unmerged');
    const html = renderWeb(state);
    expect(html).toContain(`href="${row.pr!.url}"`);
    expect(html).toContain('closed');
    expect(inboxItems(state).map(i => i.id)).toEqual(['pr-closed-unmerged:nim-libvterm']);
  });

  it('the phase filter keeps one phase and ignores names that are not phases', () => {
    const state = withFilter(realState(), 'pr-red');
    expect(visibleRows(state)).toHaveLength(snapshotCounts().get('pr-red')!);
    expect(visibleRows(state).every(r => r.phase === 'pr-red')).toBe(true);
    expect(withFilter(state, 'all').filter).toBeNull();
    expect(withFilter(state, 'bogus').filter).toBeNull();
    expect(PHASE_KEYS).toContain('unknown');
  });
});

// ---- the web rendering ------------------------------------------------------

describe('promotion-monitor web rendering', () => {
  it('one row per repository in urgency order, with PR links that carry data-ah-action', () => {
    const state = realState();
    const html = renderWeb(state);
    log(`${html.length} bytes`);
    expect(renderedRepos(html)).toEqual(state.rows.map(r => r.repo));
    expect(html).toContain('<time datetime="2026-11-04T21:17:00Z">2026-11-04 21:17 UTC</time>');
    expect(html).toContain('83 repositories');

    for (const r of snapshot().repos.filter(x => x.pr)) {
      expect(html).toContain(
        `<a href="${r.pr!.url}" target="_blank" rel="noopener noreferrer" data-ah-action="open-pr:${r.repo}">#${r.pr!.number}</a>`,
      );
    }
    // Every session in the snapshot is "not on hub": no session link at all.
    expect(html).not.toContain('open-session:');
    expect(html.match(/\(not on hub\)/g)).toHaveLength(83);
  });

  it('a known session links to its Task Details page and shows awaiting input', () => {
    const snap = snapshot();
    const r = snap.repos.find(x => x.repo === 'GuiAssert')!;
    Object.assign(r.session!, { id: 'a1b2c3d4', awaitingInput: true, idleHours: 9.2 });
    const html = renderWeb(fromPromotionStatus(snap));
    expect(html).toContain(
      '<a href="/tasks/a1b2c3d4" data-ah-action="open-session:GuiAssert">promote-gui-assert@promotions</a>',
    );
    expect(html).toContain('awaiting input');
    expect(html).toContain('idle 9 h');
  });

  it('the phase filter: chips with counts, the pressed one, and only its rows', () => {
    const state = withFilter(realState(), 'step5-owed');
    const html = renderWeb(state);
    expect(html).toContain('data-ah-action="filter:all" aria-pressed="false"');
    expect(html).toContain('data-ah-action="filter:step5-owed" aria-pressed="true"');
    for (const [phase] of snapshotCounts())
      expect(html).toContain(`data-ah-action="filter:${phase}"`);
    expect(renderedRepos(html)).toEqual(['codetracer-ton-recorder', 'isonim', 'vm-harness']);
    expect(html).toContain('Showing 3 of 83 (step5-owed).');
  });

  it('escapes repository, branch, session and message text', () => {
    const evil = '<img src=x onerror=alert(1)>';
    const state = panelState({
      message: `a <b>message</b> & "quotes"`,
      rows: [
        {
          repo: evil,
          phase: 'stabilising',
          agentsAhead: 1,
          devAhead: 0,
          stabilisation: 'agents-to-dev-2026-11-04"><script>x</script>',
          pr: null,
          branches: [],
          session: { window: '<w>', host: '"h"', id: '../../x"y' },
        },
      ],
    });
    const html = renderWeb(state);
    log(html);
    expect(html).not.toContain('<img');
    expect(html).not.toContain('<script');
    expect(html).not.toContain('<b>message');
    expect(html).not.toContain('<w>');
    expect(html).toContain('&lt;img src=x onerror=alert(1)&gt;');
    expect(html).toContain('href="/tasks/..%2F..%2Fx%22y"');
    // The repository name in an attribute stays inside its quotes.
    expect(html).toContain(`data-repo="&lt;img src=x onerror=alert(1)&gt;"`);
  });

  it('links a pull request only when its address is https, and quotes every attribute', () => {
    const row = (repo: string, url: string) => ({
      repo,
      phase: 'pr-red',
      agentsAhead: 1,
      devAhead: 0,
      stabilisation: 'agents-to-dev-2026-11-01',
      pr: { number: 7, state: 'OPEN', url, checks: 'FAILURE' },
      branches: [{ name: 'agents-to-dev-2026-11-01', tipAgeHours: 72, landed: false, pr: null }],
      session: null,
    });
    const unsafe = [
      'javascript:alert(1)',
      'JaVaScRiPt:alert(1)',
      ' javascript:alert(1)',
      'data:text/html,<script>alert(1)</script>',
      'http://github.com/o/r/pull/7',
      '/relative/pull/7',
      'not a url',
    ];
    const state = panelState({
      rows: [
        ...unsafe.map((u, i) => row(`r${i}`, u)),
        row(`q"><img src=x onerror=alert(1)>`, 'https://github.com/o/r/pull/7?a="b"&c=<d>'),
      ],
    });
    const html = renderWeb(state);
    log(html);
    expect(html).not.toMatch(/javascript:/i);
    expect(html).not.toContain('data:text');
    expect(html).not.toContain('http://');
    expect(html).not.toContain('/relative/');
    expect(html).not.toContain('<img');
    // The unsafe rows still show their pull request number, as text.
    expect(html.match(/<td data-label="PR">#7<\/td>/g)).toHaveLength(unsafe.length);
    // The https one is a link whose href, and whose action naming a hostile
    // repository, stay inside their quotes.
    expect(html).toContain(
      '<a href="https://github.com/o/r/pull/7?a=&quot;b&quot;&amp;c=&lt;d&gt;" target="_blank" rel="noopener noreferrer" data-ah-action="open-pr:q&quot;&gt;&lt;img src=x onerror=alert(1)&gt;">#7</a>',
    );
    // Parsed as a browser would: exactly one link, to https.
    const links = [...html.matchAll(/<a href="([^"]*)"[^>]*data-ah-action="open-pr:/g)].map(
      m => m[1],
    );
    expect(links).toHaveLength(1);

    // The inbox items of the same rows: no "Open pull request" action but the https one.
    const items = inboxItems(state);
    expect(items).toHaveLength(unsafe.length + 1);
    const hrefs = items.flatMap(i => i.actions.map(a => a.href));
    expect(hrefs).toEqual(['https://github.com/o/r/pull/7?a="b"&c=<d>']);
  });

  it('uses design tokens only: no literal colour or size', () => {
    const html = renderWeb(realState());
    const raw = html.match(/<style>([\s\S]*?)<\/style>/)![1]!;
    // The one literal length: the compact layout's container query, Tailwind's
    // `md` breakpoint (a query cannot read a custom property).
    const query = '@container (max-width: 48rem){';
    expect(raw.split(query)).toHaveLength(2);
    const style = raw.replace(query, '');
    expect(style).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(style).not.toMatch(/\b(rgb|rgba|hsl|hsla|oklch)\(/);
    expect(style).not.toMatch(/\d(px|rem|em|pt)\b/);
    expect(style).toContain('var(--status-error)');
    expect(style).toContain('var(--surface-card)');
    // Every rule is scoped to the panel.
    for (const rule of style.split('}').filter(Boolean)) expect(rule.trim()).toMatch(/^\.ahpm/);
  });

  it('loading, forge error, hub unreachable and empty states', () => {
    const loading = renderWeb(panelState({ status: 'loading' }));
    expect(loading).toContain('role="status">Reading GitHub and the hub…</p>');
    expect(loading).toContain('not refreshed yet');
    expect(loading).not.toContain('<table');

    const error = renderWeb(panelState({ status: 'forge-error', message: 'HTTP 401' }));
    expect(error).toContain('role="alert">HTTP 401</p>');

    const hub = renderWeb({ ...realState(), hub: 'unreachable' });
    expect(hub).toContain('The hub (macbook-2012) is unreachable');
    expect(hub.match(/\(hub unreachable\)/g)).toHaveLength(83);

    expect(renderWeb(panelState())).toContain('No repositories to show.');
    const configured = renderWeb(panelState({ message: 'No repositories configured.' }));
    expect(configured).toContain('No repositories configured.');
    expect(configured).not.toContain('No repositories to show.');
  });
});

// ---- the TUI rendering ------------------------------------------------------

describe('promotion-monitor TUI rendering', () => {
  const lines = (frame: string) => plain(frame).split('\r\n');

  it('wide band: title, counts, the most urgent rows and how many more', () => {
    const state = realState();
    const box = { cols: 118, rows: 6 };
    const frame = renderTui(state, box);
    log(plain(frame));
    const ls = lines(frame);
    expect(ls).toHaveLength(6);
    for (const l of ls) expect([...l].length).toBeLessThanOrEqual(box.cols);
    expect(ls[0]).toContain('Promotions  83 repos · refreshed 2026-11-04 21:17 UTC');
    expect(ls[1]).toContain('anomaly 1  red 10  step5 3  stale 40  pending 1  stabilising 12');
    // Rows 3-5: the three most urgent repositories, in order.
    for (let i = 0; i < 3; i++) {
      expect(ls[2 + i]!.startsWith(state.rows[i]!.phase!)).toBe(true);
      expect(ls[2 + i]).toContain(state.rows[i]!.repo);
    }
    expect(ls[5]).toBe('+80 more; the web panel lists every repository');
  });

  it('narrow band degrades to counts per phase', () => {
    const state = realState();
    const box = { cols: 40, rows: 6 };
    expect(box.cols).toBeLessThan(WIDE_MIN_COLS);
    const frame = renderTui(state, box);
    log(plain(frame));
    const ls = lines(frame);
    expect(ls.length).toBeLessThanOrEqual(6);
    for (const l of ls) expect([...l].length).toBeLessThanOrEqual(box.cols);
    for (const r of state.rows) expect(plain(frame)).not.toContain(r.repo);
    // The counts on the lines after the title add up to every repository.
    const total = [
      ...ls
        .slice(1)
        .join(' ')
        .matchAll(/ (\d+)/g),
    ].reduce((n, m) => n + Number(m[1]), 0);
    expect(total).toBe(83);
  });

  it('only standard SGR colours and no injected escape sequences', () => {
    const state = realState();
    const injected = panelState({
      rows: [{ ...state.rows[0]!, repo: 'evil\u001b]0;pwned\u0007\u001b[38;2;1;2;3mrepo' }],
      message: 'msg\u001b[2J',
    });
    for (const frame of [
      renderTui(state, { cols: 118, rows: 6 }),
      renderTui(state, { cols: 40, rows: 6 }),
      renderTui(injected, { cols: 118, rows: 6 }),
    ]) {
      const params = [...frame.matchAll(SGR)].flatMap(m => m[1]!.split(';'));
      const allowed = new Set(['0', '1', '31', '32', '33', '34', '35', '36', '39', '90']);
      for (const p of params) expect(allowed, `SGR parameter ${p}`).toContain(p);
      expect(plain(frame)).not.toContain('\u001b');
      expect(plain(frame)).not.toContain('\u0007');
    }
  });

  it('a short box shows what fits; loading and hub states take a line', () => {
    expect(lines(renderTui(realState(), { cols: 118, rows: 1 }))).toHaveLength(1);
    const loading = lines(renderTui(panelState({ status: 'loading' }), { cols: 78, rows: 6 }));
    expect(loading).toEqual([
      'Promotions  0 repos · not refreshed yet',
      'Reading GitHub and the hub…',
    ]);
    const hub = lines(renderTui({ ...realState(), hub: 'unreachable' }, { cols: 78, rows: 6 }));
    expect(hub[1]).toBe('Hub macbook-2012 unreachable: sessions unknown');
    expect(hub).toHaveLength(6);
  });
});

// ---- the inbox items --------------------------------------------------------

describe('promotion-monitor inbox-item texts', () => {
  it('the real snapshot: which conditions it raises', () => {
    const state = realState();
    const items = inboxItems(state);
    const byKind = new Map<string, number>();
    for (const i of items) byKind.set(i.kind, (byKind.get(i.kind) ?? 0) + 1);
    log(JSON.stringify([...byKind]));
    const snap = snapshot().repos;
    const redQuiet = snap.filter(
      r =>
        r.phase === 'pr-red' && r.branches.find(b => b.name === r.stabilisation)!.tipAgeHours >= 6,
    ).length;
    expect(redQuiet).toBe(6);
    expect(Object.fromEntries(byKind)).toEqual({
      'promotion.anomaly-several-open': 1,
      'promotion.pr-red': redQuiet,
      'promotion.step5-owed': snap.filter(r => r.phase === 'step5-owed').length,
      // No session in the snapshot is on the hub, so every stale branch is unowned.
      'promotion.stale-stabilising': snap.filter(r => r.phase === 'stale-stabilising').length,
    });
    for (const i of items) {
      expect(i.title.length, i.title).toBeLessThanOrEqual(120);
      expect(i.title, i.title).not.toMatch(/[&<>"']/);
      expect(i.actions).toHaveLength(1);
      expect(i.actions[0]!.kind).toBe('open');
    }
    expect(items.find(i => i.id === 'pr-red:TermAssertClient')).toMatchObject({
      title: 'TermAssertClient: PR #9 checks are red, no push for 21 h',
      actions: [{ href: 'https://github.com/metacraft-labs/TermAssertClient/pull/9' }],
    });
  });

  it('the host inbox model keeps every title and orders the items by urgency', () => {
    // The WebUI stories map items to cards without the model (its module
    // drags Node-only types into the WebUI type check); this is what makes
    // that mapping faithful: sanitization changes no title or label, and the
    // model's order is urgency, stable within an urgency.
    const snap = snapshot();
    for (const r of snap.repos.filter(x => x.session?.window === 'promote-gui-assert@promotions')) {
      Object.assign(r.session!, { id: 'feedbeef', awaitingInput: true, idleHours: 9 });
    }
    const items = inboxItems(fromPromotionStatus(snap));
    const model = new InboxModel();
    for (const i of items) model.upsert(`promotion-monitor:${INBOX_CONTRIBUTION}`, i);
    const cards = model.rendered();
    const rank: Record<string, number> = { critical: 3, high: 2, normal: 1, low: 0 };
    const expected = items.slice().sort((a, b) => rank[b.urgency]! - rank[a.urgency]!);
    log(cards.map(c => `${c.urgency} ${c.title}`).join('\n'));
    expect(cards.map(c => c.itemId)).toEqual(expected.map(i => i.id));
    expect(cards.map(c => c.title)).toEqual(expected.map(i => i.title));
    expect(cards.map(c => c.actions)).toEqual(expected.map(i => i.actions));
    expect(new Set(cards.map(c => c.source))).toEqual(new Set(['promotion-monitor']));
    expect(cards[0]!.urgency).toBe('critical');
  });

  it('pr-red waits for the configured quiet time after the last push', () => {
    const state = realState();
    const red = (h: number) =>
      inboxItems(state, { redQuietHours: h }).filter(i => i.kind === 'promotion.pr-red').length;
    expect(red(0)).toBe(10);
    expect(red(1)).toBe(9); // nim-everywhere was pushed 0.9 h before the snapshot
    expect(red(24)).toBe(0);
  });

  it('awaiting input: one item per session; stale branches with an owner raise none', () => {
    const snap = snapshot();
    for (const r of snap.repos.filter(x => x.session?.window === 'promote-gui-assert@promotions')) {
      Object.assign(r.session!, { id: 'feedbeef', awaitingInput: true, idleHours: 9 });
    }
    const items = inboxItems(fromPromotionStatus(snap));
    const awaiting = items.filter(i => i.kind === 'promotion.awaiting-input');
    expect(awaiting).toHaveLength(1);
    expect(awaiting[0]).toMatchObject({
      id: 'awaiting-input:feedbeef',
      urgency: 'critical',
      title: 'Session promote-gui-assert@promotions on nixos-ci-bare-001 awaits input (idle 9 h)',
      actions: [{ href: '/tasks/feedbeef' }],
    });
    expect(items[0]!.kind).toBe('promotion.awaiting-input');
    expect(items.some(i => i.id === 'stale-stabilising:GuiAssert-Did')).toBe(false);
  });

  it('a healthy campaign, a loading state and an unreachable hub raise nothing they should not', () => {
    const healthy = panelState({
      rows: realState().rows.filter(r =>
        ['in-sync', 'to-promote', 'pr-green', 'stabilising', 'pr-pending'].includes(r.phase!),
      ),
    });
    expect(healthy.rows.length).toBeGreaterThan(0);
    expect(inboxItems(healthy)).toEqual([]);
    expect(inboxItems({ ...realState(), status: 'loading' })).toEqual([]);
    const hub = inboxItems({ ...realState(), hub: 'unreachable' });
    expect(hub.some(i => i.kind === 'promotion.stale-stabilising')).toBe(false);
    expect(hub.some(i => i.kind === 'promotion.anomaly-several-open')).toBe(true);
  });
});

// ---- the plugin entry -------------------------------------------------------

describe('promotion-monitor plugin frames', () => {
  it('pushes the renderers output and re-renders on a filter action', async () => {
    const web: string[] = [];
    const tui: string[] = [];
    let handler: ((e: unknown) => void) | undefined;
    const ctx = {
      registerPanel: () => 'promotion-monitor:promotions',
      pushWebFrame: (_id: string, html: string, morph: string) => {
        expect(morph).toBe('outer');
        web.push(html);
      },
      pushTuiFrame: (_id: string, ansi: string) => tui.push(ansi),
      onEvent: (h: (e: unknown) => void) => {
        handler = h;
      },
      secret: () => undefined,
      options: {},
    };
    await activate(ctx);
    const expected = panelState({ message: 'No repositories configured.' });
    expect(web).toEqual([renderWeb(expected)]);
    expect(tui).toEqual([renderTui(expected)]);

    handler!({ type: 'action', name: 'filter:pr-red', surface: 'web' });
    expect(web).toHaveLength(2);
    expect(web[1]).toContain('data-ah-action="filter:pr-red" aria-pressed="true"');
    handler!({ type: 'action', name: 'open-pr:x', surface: 'web' });
    expect(web).toHaveLength(2);
  });
});
