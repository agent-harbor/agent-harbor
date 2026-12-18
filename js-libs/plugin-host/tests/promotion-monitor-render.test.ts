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
import { EMITTED_SGR_PARAMS } from '../src/tui-kit.js';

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

/** The repositories of the rendered panel, in document order. */
function renderedRepos(html: string): string[] {
  return [...html.matchAll(/ data-repo="([^"]*)"/g)].map(m => m[1]!);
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
  it('every repository once in urgency order, with PR links that carry data-ah-action', () => {
    const state = realState();
    const html = renderWeb(state);
    log(`${html.length} bytes`);
    expect(renderedRepos(html)).toEqual(state.rows.map(r => r.repo));
    expect(html).toContain('<time datetime="2026-11-04T21:17:00Z">2026-11-04 21:17 UTC</time>');
    expect(html).toContain('83 repositories');
    // The summary: anomaly 1 + pr-red 10 need someone (no session awaits input).
    const need =
      (snapshotCounts().get('anomaly-several-open') ?? 0) + (snapshotCounts().get('pr-red') ?? 0);
    expect(html).toContain(`<b>${need}</b><span>need someone</span>`);

    for (const r of snapshot().repos.filter(x => x.pr)) {
      expect(html).toContain(
        `<a href="${r.pr!.url}" target="_blank" rel="noopener noreferrer" data-ah-action="open-pr:${r.repo}">#${r.pr!.number}</a>`,
      );
    }
    // Every session in the snapshot is "not on hub": no session link at all.
    expect(html).not.toContain('open-session:');
    const owned = snapshot().repos.filter(r => r.session).length;
    expect(html.match(/<span class="ahpm-second ah-nowrap">\(not on hub\)<\/span>/g)).toHaveLength(
      owned,
    );
    // Each window and its note sit in one pair (one line above 48rem; below,
    // the note wraps under the window); the window breaks only before its
    // `@session` part, and the note not at all.
    expect(
      html.match(
        /<span class="ahpm-pair"><span class="ahpm-second"[^>]*><span class="ahpm-win"><span>[^<@]+<\/span><wbr><span>@[^<]+<\/span><\/span><\/span> <span class="ahpm-second ah-nowrap">\(not on hub\)<\/span><\/span>/g,
      ),
    ).toHaveLength(owned);
    // No session awaits input: no marker and no awaiting-input line.
    const markup = html.replace(/<style>[\s\S]*?<\/style>/, '');
    expect(markup).not.toContain('ahpm-lead');
    expect(markup).not.toContain('awaiting input');
  });

  it('a known session links to its Task Details page and shows awaiting input', () => {
    const snap = snapshot();
    const r = snap.repos.find(x => x.repo === 'GuiAssert')!;
    Object.assign(r.session!, { id: 'a1b2c3d4', awaitingInput: true, idleHours: 9.2 });
    const html = renderWeb(fromPromotionStatus(snap));
    expect(html).toContain(
      '<a href="/tasks/a1b2c3d4" data-ah-action="open-session:GuiAssert"><span class="ahpm-win"><span>promote-gui-assert</span><wbr><span>@promotions</span></span></a>',
    );
    expect(html).toContain(
      '<span class="ah-badge ah-tone-waiting"><span class="ah-dot" aria-hidden="true"></span>awaiting input</span>',
    );
    expect(html).toContain('idle 9 h');
    // GuiAssert (stabilising) now needs someone too.
    expect(html).toContain('<b>12</b><span>need someone</span>');
    // ... and shows in the first screen at every width: a badge leading the
    // pinned repository name (labelled, with a title; below 48rem only its dot
    // shows, see the style test), and a line under the figure.
    const mark =
      '<span class="ah-badge ah-tone-waiting ahpm-lead" role="img" aria-label="Awaiting input" title="Its session awaits input">' +
      '<span class="ah-dot" aria-hidden="true"></span><span class="ahpm-word">input</span></span>';
    const gui = html.match(/<tr data-repo="GuiAssert"[\s\S]*?<\/tr>/)![0];
    expect(gui).toContain(
      `<td class="ah-mono" title="GuiAssert: its session awaits input">${mark}<a href="https://github.com/`,
    );
    // The pinned cell is the row's first.
    expect(gui.indexOf(mark)).toBeLessThan(gui.indexOf('</td>'));
    expect(html.split(mark)).toHaveLength(2);
    expect(html).toMatch(
      /<b>12<\/b><span>need someone<\/span>.*?<\/p><p class="ahpm-awaiting"><span class="ah-badge ah-tone-waiting"[^>]*><span class="ah-dot" aria-hidden="true"><\/span>1 awaiting input \(1 session\)<\/span><\/p>/,
    );
  });

  it('the phase filter: chips with counts, the pressed one, and only its rows', () => {
    const state = withFilter(realState(), 'step5-owed');
    const html = renderWeb(state);
    expect(html).toContain('data-ah-action="filter:all" aria-pressed="false"');
    expect(html).toContain('data-ah-action="filter:step5-owed" aria-pressed="true"');
    for (const [phase, n] of snapshotCounts()) {
      expect(html).toMatch(
        new RegExp(
          `class="ah-chip" data-ah-action="filter:${phase}" aria-pressed="(true|false)"[^>]*>.*?<span class="ah-muted">${n}</span></button>`,
        ),
      );
    }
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
          session: { window: '<w>@"><i>', host: '"h"', id: '../../x"y', awaitingInput: true },
        },
      ],
    });
    // The same hostile window and host on a session the hub does not know,
    // with the hub reachable and unreachable (the host goes into a title).
    const unknown = { window: '<w>@"><i>', host: '"h"><img src=x>', id: null };
    const html = [
      renderWeb(state),
      ...(['reachable', 'unreachable'] as const).map(hub =>
        renderWeb(panelState({ hub, rows: [{ ...state.rows[0]!, session: unknown }] })),
      ),
    ].join('');
    log(html);
    expect(html).not.toContain('<img');
    expect(html).not.toContain('<script');
    expect(html).not.toContain('<b>message');
    expect(html).not.toContain('<w>');
    expect(html).not.toContain('<i>');
    expect(html).not.toContain('"h"');
    // The window splits before its `@` part, each part escaped; the host
    // stays inside the hub-unreachable title's quotes.
    expect(html).toContain('<span>&lt;w&gt;</span><wbr><span>@&quot;&gt;&lt;i&gt;</span>');
    expect(html).toContain(
      'title="on &quot;h&quot;&gt;&lt;img src=x&gt;; hub unreachable, session state unknown"',
    );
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
    // Every row shows its pull request number once; only the https one links it.
    expect(html.match(/#7\b/g)).toHaveLength(unsafe.length + 1);
    expect(html.match(/>#7<\/a>/g)).toHaveLength(1);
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

  it('reads kit tokens only: no literal colour, no WebUI token, no font of its own', () => {
    // specs/Design-System/UI-Kit.md § The Extension Page Kit: the fragment
    // opts in with `ah-kit` on its root, and its own <style> holds only what
    // the kit lacks, reading `--ah-*` tokens only. (The WebUI's guard
    // "first-party plugins use the kit" scans every story state of every
    // plugin with the kit's own checker; this is the plugin's own check.)
    const html = renderWeb(realState());
    expect(html).toMatch(/^<section class="ah-kit ah-panel ahpm" data-ah-panel="promotions"/);
    const raw = html.match(/<style>([\s\S]*?)<\/style>/)![1]!;
    log(raw);
    // The narrow-box container query (the kit panel's named container) and
    // the scroll cue's keyframes and feature guard are the only at-rules.
    const query = '@container ah-panel (max-width: 48rem){';
    expect(raw.split(query)).toHaveLength(2);
    const keyframes = '@keyframes ahpm-cue{0%,90%{opacity:1}100%{opacity:0}}';
    expect(raw.split(keyframes)).toHaveLength(2);
    const guard = '@supports (animation-timeline: --ahpm-x){';
    expect(raw.split(guard)).toHaveLength(2);
    const style = raw.replace(query, '').replace(guard, '').replace(keyframes, '');
    expect(style).not.toContain('@');
    // Every var() is a kit token; no colour literal of any kind.
    const vars = [...style.matchAll(/var\((--[\w-]+)/g)].map(m => m[1]!);
    expect(vars.length).toBeGreaterThan(5);
    for (const v of vars) expect(v).toMatch(/^--ah-/);
    expect(style).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(style).not.toMatch(/\b(rgba?|hsla?|hwb|lab|lch|oklab|oklch|color)\(/);
    // No font family or weight scale of its own beyond the kit's; sizes are
    // the kit's type scale.
    expect(style).not.toContain('font-family');
    for (const m of style.matchAll(/font-size:([^;}]*)/g))
      expect(m[1]).toMatch(/^var\(--ah-text-(xs|sm|lg|xl|2xl)\)$/);
    // Every colour-bearing value is a kit token, currentColor or transparent.
    const keywords = [
      'transparent',
      'currentColor',
      'linear-gradient',
      'to',
      'right',
      'solid',
      'px',
      'none',
      'underline',
    ];
    const colourProps = [
      ...style.matchAll(
        /(?:^|[;{])((?:color|background|border|outline)(?:-[a-z]+)*|box-shadow|fill|stroke|text-decoration(?:-color)?):([^;}]*)/g,
      ),
    ];
    expect(colourProps.length).toBeGreaterThan(4);
    for (const m of colourProps) {
      const v = m[2]!.replace(/var\(--ah-[a-z0-9-]+\)/g, '').replace(/\d+/g, '');
      for (const word of v.match(/[A-Za-z][\w-]*/g) ?? []) expect(keywords, m[0]).toContain(word);
    }
    // Every rule is scoped to the panel.
    for (const rule of style.split('}').filter(Boolean)) expect(rule.trim()).toMatch(/^\.ahpm/);
  });

  it('words in a status tone are kit badges and callouts (the kit holds their contrast)', () => {
    // The word of a status is drawn by the kit in its tone's text colour
    // (`--ah-tone-<state>-text`) on the tone's tint, whose contrast the kit's
    // "ui-kit tone contrast" guard holds to 4.5:1 in every theme; the dot and
    // the glyph take the tone itself. So each toned word sits directly in an
    // `ah-badge` or `ah-callout` with an `ah-tone-*` class, after its dot or
    // glyph, and the plugin's own style colours no word by tone.
    const sessions = fromPromotionStatus(
      (() => {
        const snap = snapshot();
        Object.assign(snap.repos.find(x => x.repo === 'GuiAssert')!.session!, {
          id: 'a1b2c3d4',
          awaitingInput: true,
          idleHours: 9,
        });
        return snap;
      })(),
    );
    const markup = [
      renderWeb(sessions),
      renderWeb({ ...realState(), hub: 'unreachable' }),
      renderWeb(panelState({ status: 'loading' })),
      renderWeb(panelState({ status: 'forge-error', message: 'HTTP 401' })),
    ].join('');
    for (const re of [
      /ahpm-lead"[^>]*><span class="ah-dot" aria-hidden="true"><\/span><span class="ahpm-word">input</,
      /<p class="ahpm-awaiting"><span class="ah-badge ah-tone-waiting"[^>]*><span class="ah-dot" aria-hidden="true"><\/span>1 awaiting input/,
      /<span class="ah-badge ah-tone-waiting"><span class="ah-dot" aria-hidden="true"><\/span>awaiting input</,
      /ah-callout ah-tone-warning ahpm-banner" role="status"><span class="ah-dot" aria-hidden="true"><\/span>The hub/,
      /ah-callout ah-tone-active ahpm-banner" role="status"><span class="ah-dot" aria-hidden="true"><\/span>Reading/,
      /ah-callout ah-tone-error ahpm-banner" role="alert"><span class="ah-dot" aria-hidden="true"><\/span>HTTP 401/,
      /<span class="ah-badge ah-tone-success"><span aria-hidden="true">✓<\/span>passing<\/span>/,
    ])
      expect(markup).toMatch(re);
    // No toned element other than the kit's marks, and no tone colour in the
    // plugin's own rules.
    for (const m of markup.matchAll(/class="([^"]*\bah-tone-[^"]*)"/g)) {
      expect(m[1], m[0]).toMatch(/\b(ah-badge|ah-callout|ah-dot)\b|^ah-tone-[a-z]+$/);
    }
    const style = renderWeb(realState()).match(/<style>([\s\S]*?)<\/style>/)![1]!;
    expect(style).not.toMatch(/--ah-tone/);
  });

  it('loading, forge error, hub unreachable and empty states', () => {
    const loading = renderWeb(panelState({ status: 'loading' }));
    expect(loading).toMatch(
      /role="status"><span class="ah-dot" aria-hidden="true"><\/span>Reading GitHub and the hub…<\/p>/,
    );
    expect(loading).toContain('not refreshed yet');
    expect(loading).not.toContain('data-repo=');

    const error = renderWeb(panelState({ status: 'forge-error', message: 'HTTP 401' }));
    expect(error).toContain(
      'role="alert"><span class="ah-dot" aria-hidden="true"></span>HTTP 401</p>',
    );

    const hub = renderWeb({ ...realState(), hub: 'unreachable' });
    expect(hub).toContain(
      '<p class="ah-callout ah-tone-warning ahpm-banner" role="status"><span class="ah-dot" aria-hidden="true"></span>The hub (macbook-2012) is unreachable',
    );
    // The banner says it once; the rows carry no note (it wrapped the session
    // cell onto a second line), only a title, and no no-wrap pair.
    expect(hub).not.toContain('(hub unreachable)');
    expect(hub).not.toContain('(not on hub)');
    // (Only the header's "refreshed <time>" unit is no-wrap.)
    const rows = hub.slice(hub.indexOf('<table'));
    expect(rows).toContain('<tr ');
    expect(rows).not.toMatch(/ah-nowrap|ahpm-pair/);
    expect(hub).toContain(
      '<span class="ahpm-second" title="on nixos-ci-bare-002; hub unreachable, session state unknown"><span class="ahpm-win"><span>promote-small-libs</span><wbr><span>@promotions</span></span></span>',
    );
    const owned = snapshot().repos.filter(r => r.session).length;
    expect(hub.match(/hub unreachable, session state unknown/g)).toHaveLength(owned);

    expect(renderWeb(panelState())).toContain('No repositories to show.');
    const configured = renderWeb(panelState({ message: 'No repositories configured.' }));
    expect(configured).toContain('No repositories configured.');
    expect(configured).not.toContain('No repositories to show.');
  });
});

describe('promotion-monitor web table', () => {
  it('one row per repository under nine aligned columns', () => {
    const html = renderWeb(realState());
    expect(html.match(/<tr data-repo=/g)).toHaveLength(83);
    const heads = [...html.matchAll(/<th scope="col"[^>]*>([^<]*)<\/th>/g)].map(m => m[1]);
    expect(heads).toEqual([
      'Repository',
      'Phase',
      'Ahead',
      'Dev',
      'Stabilisation branch',
      'Age',
      'PR',
      'Checks',
      'Session',
    ]);
    // The branch column drops the shared prefix; the full name is the title.
    expect(html).toContain('<span title="agents-to-dev-2026-11-04">2026-11-04</span>');
    // nixos-modules (the anomaly) lists both unlanded branches.
    const anomaly = html.match(/<tr data-repo="nixos-modules"[\s\S]*?<\/tr>/)![0];
    expect(anomaly.match(/title="agents-to-dev-/g)).toHaveLength(2);
    // The host is the session's title; the column stays narrow.
    expect(html).toContain(
      '<span class="ahpm-second" title="on nixos-ci-bare-002"><span class="ahpm-win"><span>promote-small-libs</span><wbr><span>@promotions</span></span></span>',
    );
    // A row without a pull request shows a dash in PR and in Checks, like the
    // other empty cells; the two green pull requests show "passing".
    const noPr = snapshot().repos.filter(r => !r.pr).length;
    const dash = '<span class="ah-muted">—</span>';
    expect(html.split(`<td class="ah-mono">${dash}</td><td>${dash}</td>`)).toHaveLength(noPr + 1);
    const green = snapshot().repos.filter(r => r.pr?.checks === 'SUCCESS').length;
    expect(green).toBe(2);
    // The verdict is a kit badge: its glyph and word on the tone's tint.
    expect(
      html.match(
        /<span class="ah-badge ah-tone-success"><span aria-hidden="true">✓<\/span>passing<\/span>/g,
      ),
    ).toHaveLength(green);
    const red = snapshot().repos.filter(r =>
      ['FAILURE', 'ERROR'].includes(r.pr?.checks ?? ''),
    ).length;
    expect(red).toBeGreaterThan(0);
    expect(
      html.match(
        /<span class="ah-badge ah-tone-error"><span aria-hidden="true">✗<\/span>failing<\/span>/g,
      ),
    ).toHaveLength(red);
  });

  it('stays inside its box: the table scrolls in its own container, the repository column pinned', () => {
    const html = renderWeb(realState());
    const style = html.match(/<style>([\s\S]*?)<\/style>/)![1]!;
    // The kit's panel is the query container (`container: ah-panel`) and
    // never widens past its box (`min-width: 0`); the kit's `ah-scroll-x`
    // pins the first column; the plugin adds the vertical scroll.
    expect(html).toContain(
      '<div class="ahpm-scrollbox"><div class="ah-scroll-x ahpm-scroll"><table class="ah-table">',
    );
    expect(style).toMatch(/\.ahpm-scroll\{overflow:auto;max-height:640px\}/);
    // Below 48rem: the pinned column narrows with an edge the others scroll
    // under; the awaiting-input marker keeps only its dot (its word hidden,
    // the badge's fill dropped), so the name keeps the cell; the session
    // column drops its 304 px minimum to 168 px (narrower than the room
    // beside the pinned column at 390 px and in one 400 px cell) and its
    // window-and-note pair wraps; the scroll box's right edge fades into the
    // panel, driven by the sideways scroll so that it fades out at the end.
    expect(style).toContain(
      '@container ah-panel (max-width: 48rem){.ahpm table th:first-child,.ahpm table td:first-child{border-right:1px solid var(--ah-border-quiet)}' +
        '.ahpm table td:first-child{max-width:128px;overflow:hidden;text-overflow:ellipsis}' +
        '.ahpm-lead{gap:0;padding:0;background:transparent}' +
        '.ahpm-lead>.ahpm-word{display:none}' +
        '.ahpm td:last-child{min-width:168px}' +
        '.ahpm-pair{white-space:normal}' +
        '.ahpm-scroll{scroll-timeline:--ahpm-x x}' +
        '.ahpm-scrollbox{timeline-scope:--ahpm-x}' +
        '.ahpm-scrollbox::after{content:"";position:absolute;top:0;right:0;bottom:0;width:32px;pointer-events:none;background:linear-gradient(to right,transparent,var(--ah-page))}' +
        '@supports (animation-timeline: --ahpm-x){.ahpm-scrollbox::after{animation:ahpm-cue linear both;animation-timeline:--ahpm-x}}}',
    );
    // Above 48rem the session column keeps its width and the pair one line;
    // a window name breaks only before its `@session` part, the note never.
    const wide = style.slice(0, style.indexOf('@container'));
    expect(wide).toContain('.ahpm td:last-child{white-space:normal;min-width:304px}');
    expect(wide).toContain('.ahpm-pair{white-space:nowrap}');
    expect(wide).toContain('.ahpm-win>span{white-space:nowrap}');
    expect(wide).toContain('.ahpm table{white-space:nowrap}');
    // The pinned column has no right edge above 48rem.
    expect(wide).not.toContain('border-right');
    expect(style).toMatch(/\.ahpm-scrollbox\{position:relative;/);
    // The header, figure and filter row wrap rather than widen the panel
    // (the kit's panel head and toolbar wrap; the figure is the plugin's).
    expect(html).toContain(
      '<header class="ah-panel-head"><h3>Promotions</h3><span class="ah-panel-meta">',
    );
    expect(html).toContain('<nav class="ah-toolbar" aria-label="Filter by phase">');
    expect(style).toMatch(/\.ahpm-figure\{[^}]*flex-wrap:wrap/);
    // "refreshed <time>" wraps as one unit.
    expect(html).toMatch(
      /<span class="ah-nowrap">refreshed <time datetime="[^"]+">[^<]+<\/time><\/span>/,
    );
  });

  it('the scroll cue fades out only where scroll-driven animations run', () => {
    // Without them (Firefox) a 0s fill-both animation would apply opacity 0
    // and hide the cue; behind the guard the cue there simply stays visible.
    const style = renderWeb(realState()).match(/<style>([\s\S]*?)<\/style>/)![1]!;
    const guarded = style.match(/@supports \(animation-timeline: --ahpm-x\)\{([^{}]*\{[^{}]*\})\}/);
    expect(guarded).not.toBeNull();
    expect(guarded![1]).toBe(
      '.ahpm-scrollbox::after{animation:ahpm-cue linear both;animation-timeline:--ahpm-x}',
    );
    // No animation anywhere outside the guard.
    const outside = style.replace(guarded![0], '');
    expect(outside).not.toMatch(/animation(-timeline)?:/);
    // The guard sits inside the narrow-box query.
    expect(style.indexOf('@supports')).toBeGreaterThan(
      style.indexOf('@container ah-panel (max-width: 48rem){'),
    );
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

  it('only ah-tui-kit tones (its SGR indices and attributes) and no injected escape sequences', () => {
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
      // The kit's tones only: TCT-AREQ2's role indices and bold, dim, reverse.
      const allowed = new Set(EMITTED_SGR_PARAMS.map(String));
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

describe('promotion-monitor TUI title keeps the last refresh in any box', () => {
  const lines = (frame: string) => plain(frame).split('\r\n');

  it('drops words around the refresh time before the time, and shows the next read when there is room', () => {
    const state = { ...realState(), nextRefreshAt: '2026-11-04T21:22:00.000Z' };
    // Wide: the full date, then the next read.
    expect(lines(renderTui(state, { cols: 118, rows: 6 }))[0]).toBe(
      'Promotions  83 repos · refreshed 2026-11-04 21:17 UTC · next 21:22 UTC',
    );
    // Each narrower box keeps the time of day, never cut.
    const expected: [number, string][] = [
      [59, 'Promotions  83 repos · refreshed 2026-11-04 21:17 UTC'],
      [50, 'Promotions  83 repos · refreshed 21:17 UTC'],
      [40, 'Promotions  83 repos · 21:17 UTC'],
      [30, 'Promotions  83 · 21:17 UTC'],
    ];
    for (const [cols, title] of expected) {
      const ls = lines(renderTui(state, { cols, rows: 6 }));
      expect(ls[0], `${cols} columns`).toBe(title);
      for (const l of ls) expect([...l].length).toBeLessThanOrEqual(cols);
    }
    // Below even that, the last form is cut to the box.
    const tiny = lines(renderTui(state, { cols: 20, rows: 3 }))[0]!;
    expect([...tiny]).toHaveLength(20);
    expect(tiny.endsWith('…')).toBe(true);
    // The web header shows the next read too, and no next read without one.
    expect(renderWeb(state)).toContain(
      '<span class="ah-nowrap" data-ah-next-refresh>next <time datetime="2026-11-04T21:22:00.000Z">21:22 UTC</time></span>',
    );
    expect(renderWeb(realState())).not.toContain('data-ah-next-refresh');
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
    // No box reported yet: laid out for the panel's minSize (PF-AREQ3).
    expect(tui).toEqual([renderTui(expected, { cols: 40, rows: 3 })]);

    handler!({ type: 'action', name: 'filter:pr-red', surface: 'web' });
    expect(web).toHaveLength(2);
    expect(web[1]).toContain('data-ah-action="filter:pr-red" aria-pressed="true"');
    handler!({ type: 'action', name: 'open-pr:x', surface: 'web' });
    expect(web).toHaveLength(2);
  });
});
