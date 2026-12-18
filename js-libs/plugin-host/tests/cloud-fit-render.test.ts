// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * CFM-M3 "cloud-fit panel state, web and TUI rendering, inbox items"
 * (milestones/2026-12-15-Workspace-Cloud-Fit-Panel.milestones.org;
 * specs/Workspace-Cloud-Fit-Monitor.md § Panel, § Inbox items).
 *
 * The plugin's pure state, renderers and inbox conditions over synthetic
 * states (`cloud-fit-states.ts`) built through the plugin's own pipeline.
 * The web frame is parsed with a real DOM parser (jsdom), not regular
 * expressions, so what is checked is what a browser would build.
 */

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';
import { renderWeb } from '../plugins/cloud-fit-monitor/render-web.mjs';
import { WIDE_MIN_COLS, renderTui } from '../plugins/cloud-fit-monitor/render-tui.mjs';
import { inboxChanges, inboxItems } from '../plugins/cloud-fit-monitor/inbox-items.mjs';
import {
  PAGE_ROWS,
  panelState,
  reduceEvent,
  rowOf,
  verdictOf,
  visibleRows,
  type PanelState,
} from '../plugins/cloud-fit-monitor/panel-state.mjs';
import { DEFAULT_TIERS, tierSpecs } from '../plugins/cloud-fit-monitor/fit.mjs';
import { PRICED_ON, estimate, rentalFor } from '../plugins/cloud-fit-monitor/pricing.mjs';
import { DEFAULT_BUDGET } from '../src/live-host.js';
import {
  emptyState,
  fixtureRecords,
  NOW,
  SETTINGS,
  viewsOf,
  workspaceState,
} from './cloud-fit-states.js';

const dom = (html: string) => new JSDOM(`<!doctype html><body>${html}</body>`).window.document;
const rowKeys = (doc: Document) =>
  [...doc.querySelectorAll('tbody tr[data-repo]')].map(tr => tr.getAttribute('data-repo'));
const act = (state: PanelState, name: string) => reduceEvent(state, { type: 'action', name })!;

describe('panel state', () => {
  it('lists every repository once, the most constrained first for the selected tier', () => {
    const state = workspaceState();
    expect(state.tier).toBe('claude-code-web');
    // By verdict (VERDICTS order: does-not-fit, fits-with-tuning, fits,
    // incomplete, unmeasured), then by disk need or its lower bound, largest first.
    expect(visibleRows(state).map(r => [r.key, verdictOf(r, state)])).toEqual([
      ['main:gamma-app', 'does-not-fit'],
      ['main:alpha-service', 'fits'],
      ['delta-docs', 'fits'],
      ['other:alpha-service', 'incomplete'],
      ['main:beta-lib', 'incomplete'],
      ['zeta-tool', 'incomplete'],
      ['omega-new', 'unmeasured'],
    ]);
  });

  it('the first page shows every fitting repository even when more than a page is incomplete', () => {
    // The operator's case: on one tier about 90 repositories were incomplete
    // and every fitting one fell past row 100.
    const base = workspaceState();
    const partial = base.rows.find(r => verdictOf(r, base) === 'incomplete')!;
    const clones = Array.from({ length: PAGE_ROWS + 50 }, (_, i) => ({
      ...partial,
      key: `bulk:partial-${i}`,
      repo: `partial-${i}`,
    }));
    const state = { ...base, rows: [...clones, ...base.rows] };
    const fitting = state.rows.filter(r => verdictOf(r, state) === 'fits').map(r => r.key);
    expect(fitting.sort()).toEqual(['delta-docs', 'main:alpha-service']);
    const page = rowKeys(dom(renderWeb(state)));
    expect(page).toHaveLength(PAGE_ROWS);
    for (const key of fitting) expect(page).toContain(key);
    // The verdict tabs follow the same order.
    const tabs = [...dom(renderWeb(state)).querySelectorAll('[data-ah-action^="verdict:"]')].map(
      b => b.getAttribute('data-ah-action'),
    );
    expect(tabs).toEqual([
      'verdict:all',
      'verdict:does-not-fit',
      'verdict:fits',
      'verdict:incomplete',
      'verdict:unmeasured',
    ]);
  });

  it('filters by verdict, freshness and search; sorts and reverses; expands; ignores unknown actions', () => {
    let s = workspaceState();
    s = act(s, 'verdict:incomplete');
    expect(visibleRows(s).map(r => r.key)).toEqual([
      'other:alpha-service',
      'main:beta-lib',
      'zeta-tool',
    ]);
    s = act(s, 'verdict:all');
    s = act(s, 'fresh:stale');
    expect(visibleRows(s).map(r => r.key)).toEqual(['delta-docs']);
    s = act(s, 'fresh:all');
    s = reduceEvent(s, { type: 'input', name: 'search', value: 'ALPHA' })!;
    expect(visibleRows(s).map(r => r.key)).toEqual(['main:alpha-service', 'other:alpha-service']);
    s = reduceEvent(s, { type: 'input', name: 'search', value: '' })!;
    s = act(s, 'sort:bundle');
    expect(s.sort).toEqual({ key: 'bundle', dir: 'desc' });
    expect(visibleRows(s)[0]!.key).toBe('main:gamma-app');
    s = act(s, 'sort:bundle');
    expect(s.sort.dir).toBe('asc');
    expect(visibleRows(s)[0]!.key).toBe('omega-new');
    s = act(s, 'tier:cursor-cloud');
    expect(verdictOf(visibleRows(s).find(r => r.key === 'main:gamma-app')!, s)).toBe('incomplete');
    s = act(s, 'expand:delta-docs');
    expect(s.expanded).toBe('delta-docs');
    expect(act(s, 'expand:delta-docs').expanded).toBeNull();
    // The negative control: what names nothing known changes nothing.
    for (const name of [
      'tier:nope',
      'verdict:nope',
      'sort:nope',
      'expand:nope',
      'bogus',
      'filter:x',
    ]) {
      expect(reduceEvent(s, { type: 'action', name }), name).toBeNull();
    }
    expect(reduceEvent(s, { type: 'input', name: 'other', value: 'x' })).toBeNull();
  });
});

describe('web rendering', () => {
  it('renders every visible row once, in order, with its verdict, and only https links', () => {
    const state = workspaceState();
    const doc = dom(renderWeb(state));
    const keys = rowKeys(doc);
    // The vacuity guard: the rows are the state's visible rows, non-empty.
    expect(keys.length).toBeGreaterThan(0);
    expect(keys).toEqual(visibleRows(state).map(r => r.key));
    expect(doc.querySelector('section.ahcf')?.getAttribute('data-ah-panel')).toBe('cloud-fit');
    expect(doc.querySelector('tr[data-repo="main:gamma-app"]')?.getAttribute('data-verdict')).toBe(
      'does-not-fit',
    );
    expect(doc.querySelector('tr[data-repo="delta-docs"]')?.getAttribute('data-fresh')).toBe(
      'stale',
    );
    for (const a of doc.querySelectorAll('a[href]'))
      expect(a.getAttribute('href')).toMatch(/^https:\/\//);
    // One dot per tier per row, and one tier chip per tier.
    expect(doc.querySelectorAll('tr[data-repo="main:gamma-app"] .ahcf-dots .ah-dot')).toHaveLength(
      DEFAULT_TIERS.length,
    );
    expect(
      [...doc.querySelectorAll('[data-ah-action^="tier:"]')].map(b =>
        b.getAttribute('aria-pressed'),
      ),
    ).toEqual(DEFAULT_TIERS.map(t => String(t.id === 'claude-code-web')));
    // The search box is a model binding holding the search.
    const search = doc.querySelector('input[data-ah-model="search"]') as HTMLInputElement;
    expect(search.getAttribute('value')).toBe('');
    // A disk need that is only a lower bound says so.
    expect(doc.querySelector('tr[data-repo="main:beta-lib"]')?.textContent).toContain('≥');
    // On the kit: the root opts in, and its own style reads kit tokens only
    // (no literal colour, no WebUI token; the WebUI's "first-party plugins use
    // the kit" guard scans every story state with the kit's own checker).
    expect(doc.querySelector('section')?.className).toBe('ah-kit ah-panel ahcf');
    const style = doc.querySelector('style')?.textContent ?? '';
    expect(style).not.toMatch(/#[0-9a-f]{3,8}\b|\b(rgba?|hsla?|oklch|oklab)\(/i);
    const vars = [...style.matchAll(/var\((--[\w-]+)/g)].map(m => m[1]);
    expect(vars.length).toBeGreaterThan(5);
    for (const v of vars) expect(v).toMatch(/^--ah-/);
    // Sortable headers and expandable rows are the kit's ARIA patterns.
    expect(
      doc.querySelector('th[aria-sort="ascending"], th[aria-sort="descending"]'),
    ).not.toBeNull();
    expect(doc.querySelector('tr[data-repo="main:gamma-app"]')?.getAttribute('aria-expanded')).toBe(
      'false',
    );
  });

  it('expands a row into its breakdown, with provenance, the regression and the measure command', () => {
    const state = act(workspaceState(), 'expand:delta-docs');
    const doc = dom(renderWeb(state));
    const detail = doc.querySelector('tr.ah-detail[data-detail="delta-docs"]');
    expect(detail).not.toBeNull();
    const text = detail!.textContent ?? '';
    expect(text).toContain('test memory peak');
    expect(text).toContain('passive-runquota @ ffffffffffff');
    expect(text).toContain('manual @ eeeeeeeeeeee');
    expect(text).toMatch(/Grew: test memory peak 900 MiB → 1\.07 GiB \(\+22 %\)/);
    expect(text).toContain('60 commits behind main');
    expect(text).toContain('ah-cloud-fit measure --checkout');
    // The detail row directly follows its row.
    expect(doc.querySelector('tr[data-repo="delta-docs"]')?.nextElementSibling).toBe(detail);
  });

  it('escapes every string from a record', () => {
    const records = fixtureRecords().slice(0, 1);
    const evil = { ...records[0]!, repo: 'x<script>alert(1)</script>', scope: '' };
    // The renderer must escape even what the record validator would refuse.
    const views = [...viewsOf([evil]).values()];
    const rows = views.map(v => rowOf(v, null, SETTINGS, NOW));
    const html = renderWeb(panelState({ tiers: DEFAULT_TIERS, rows, expanded: rows[0]!.key }));
    expect(html).not.toContain('<script>');
    expect(dom(html).querySelectorAll('script')).toHaveLength(0);
    expect(html).toContain('x&lt;script&gt;');
  });

  it('says what to do when nothing is measured, and shows loading and error banners', () => {
    expect(dom(renderWeb(emptyState())).body.textContent).toContain('ah-cloud-fit import-baseline');
    const loading = panelState({ tiers: DEFAULT_TIERS, status: 'loading' });
    expect(dom(renderWeb(loading)).querySelector('[role="status"]')?.textContent).toContain(
      'Reading',
    );
    const error = workspaceState({
      status: 'error',
      message: 'Reading the measurements failed: boom',
    });
    const doc = dom(renderWeb(error));
    expect(doc.querySelector('[role="alert"]')?.textContent).toContain('boom');
    expect(rowKeys(doc).length).toBe(7);
  });
});

describe('tier hardware', () => {
  const specOf = (doc: Document) => doc.querySelector('.ahcf-tierspec');

  it("prints the selected tier's hardware directly below the tier selector", () => {
    const doc = dom(renderWeb(workspaceState()));
    const nav = doc.querySelector('nav[aria-label="Cloud tier"]')!;
    // The very next element after the selector is the tier box, the line its first.
    const box = nav.nextElementSibling!;
    expect(box.className).toBe('ah-card ahcf-tierbox');
    expect(box.firstElementChild).toBe(specOf(doc));
    expect(box.getAttribute('data-tier')).toBe('claude-code-web');
    expect(specOf(doc)!.textContent).toBe(
      'Claude Code Web 4 vCPU · 16 GiB RAM, no swap · 30 GiB disk',
    );
  });

  it('shows swap and the note when the tier has them, and changes when another tier is selected', () => {
    let state = act(workspaceState(), 'tier:antigravity-ultra');
    let spec = specOf(dom(renderWeb(state)))!;
    expect(spec.parentElement!.getAttribute('data-tier')).toBe('antigravity-ultra');
    expect(spec.textContent).toBe(
      'Antigravity Ultra 4 vCPU · 15 GiB RAM + 7 GiB swap · 90 GiB disk · free root overlay',
    );
    state = act(state, 'tier:codex-plus');
    spec = specOf(dom(renderWeb(state)))!;
    expect(spec.textContent).toBe('Codex Plus 2 vCPU · 8 GiB RAM, no swap · 8 GiB disk');
    expect(spec.textContent).not.toContain('swap +');
    // Every tier's line is the one its tab's tooltip carries.
    const doc = dom(renderWeb(state));
    for (const t of DEFAULT_TIERS)
      expect(doc.querySelector(`[data-ah-action="tier:${t.id}"]`)!.getAttribute('title')).toBe(
        tierSpecs(t),
      );
  });

  it('formats a custom tier without stated swap and without a note', () => {
    expect(tierSpecs({ id: 'x', name: 'X', vcpu: 8, ramGiB: 15.6, diskGiB: 247 })).toBe(
      '8 vCPU · 15.6 GiB RAM · 247 GiB disk',
    );
  });

  it('is not drawn before any repository is listed', () => {
    expect(specOf(dom(renderWeb(emptyState())))).toBeNull();
  });
});

describe('rental calculator and LLM billing', () => {
  const input = (state: PanelState, name: string, value: string) =>
    reduceEvent(state, { type: 'input', name, value });
  const rent = (state: PanelState) => {
    const doc = dom(renderWeb(state));
    const cell = (provider: string, what: string) =>
      doc.querySelector(`[data-provider="${provider}"] [data-rent="${what}"]`)?.textContent;
    return {
      doc,
      hetzner: cell('Hetzner', 'monthly'),
      hetznerHourly: cell('Hetzner', 'hourly'),
      aws: cell('AWS', 'monthly'),
      awsHourly: cell('AWS', 'hourly'),
    };
  };

  it('picks the cheapest listed server at least as large as the tier, with storage for its disk', () => {
    // 30 GiB = 32.2 GB -> 33 GB; CX43 (8 vCPU, 16 GB, 160 GB) needs no volume.
    const claude = rentalFor(DEFAULT_TIERS.find(t => t.id === 'claude-code-web')!);
    expect(claude.hetzner).toMatchObject({ plan: { name: 'CX43' }, volumeGB: 0 });
    expect(claude.aws).toMatchObject({ instance: { name: 't3.xlarge' }, gp3GB: 33 });
    // 4 vCPU, 15 GiB: CX43 (CX33 has 8 GB); 90 GiB = 96.6 GB -> 97 GB fits its 160 GB.
    const ultra = rentalFor(DEFAULT_TIERS.find(t => t.id === 'antigravity-ultra')!);
    expect(ultra.hetzner).toMatchObject({ plan: { name: 'CX43' }, volumeGB: 0 });
    expect(ultra.aws).toMatchObject({ instance: { name: 't3.xlarge' }, gp3GB: 97 });
    // A disk past the plan's adds a volume: CX33's 80 GB plus 12 GB.
    const disky = rentalFor({ id: 'z', name: 'Z', vcpu: 4, ramGiB: 8, diskGiB: 85 });
    expect(disky.hetzner).toMatchObject({ plan: { name: 'CX33' }, volumeGB: 12 });
    // A volume is never under Hetzner's 10 GB minimum; a tier no plan holds has none.
    const tiny = rentalFor({ id: 'x', name: 'X', vcpu: 2, ramGiB: 8, diskGiB: 75 });
    expect(tiny.hetzner?.volumeGB).toBe(10);
    const huge = rentalFor({ id: 'y', name: 'Y', vcpu: 64, ramGiB: 256, diskGiB: 10 });
    expect(huge.hetzner).toBeNull();
    expect(huge.aws).toBeNull();
  });

  it('prices hours of use, holds Hetzner to its monthly cap, and multiplies by VMs', () => {
    const claude = rentalFor(DEFAULT_TIERS.find(t => t.id === 'claude-code-web')!);
    // 8 h/day = 243.3 h: Hetzner 0.0264 x 243.3 = 6.42; AWS 0.167 x 243.3 + 33 x 0.08 = 43.28.
    const day = estimate(claude, 8, 1);
    expect(day.hetzner!.monthly).toBeCloseTo(6.424, 3);
    expect(day.aws!.monthly).toBeCloseTo(43.277, 3);
    // 24 h/day = 730 h: Hetzner 19.27 is capped at 16.49; 3 VMs triple both.
    const full = estimate(claude, 24, 3);
    expect(full.hetzner!.monthly).toBeCloseTo(3 * 16.49, 6);
    expect(full.aws!.monthly).toBeCloseTo(3 * (0.167 * 730 + 33 * 0.08), 6);
    // Out-of-range inputs are held to 1..24 and 1..100.
    expect(estimate(claude, 99, 0)).toMatchObject({ hoursPerDay: 24, vms: 1 });
  });

  it('the calculator sits in the tier box and its inputs change the estimates live', () => {
    let state = workspaceState();
    let r = rent(state);
    const box = r.doc.querySelector('.ahcf-tierbox')!;
    expect(box.querySelector('[data-ah-model="rent-hours"]')!.getAttribute('value')).toBe('8');
    expect(box.querySelector('[data-ah-model="rent-vms"]')!.getAttribute('value')).toBe('1');
    expect([r.hetzner, r.aws]).toEqual(['€6.42/mo', '$43.28/mo']);
    expect([r.hetznerHourly, r.awsHourly]).toEqual(['€0.026/h', '$0.178/h']);
    expect(box.textContent).toContain(`Prices of ${PRICED_ON}`);
    expect(box.textContent).toContain('CX43 (8 vCPU · 16 GB · 160 GB), €0.026/h up to €16.49/mo');
    // Hours a day: 24 reaches Hetzner's cap.
    state = input(state, 'rent-hours', '24')!;
    expect(state.rentHours).toBe(24);
    r = rent(state);
    expect([r.hetzner, r.aws]).toEqual(['€16.49/mo', '$124.55/mo']);
    // Concurrent VMs multiply.
    state = input(state, 'rent-vms', '3')!;
    r = rent(state);
    expect([r.hetzner, r.aws]).toEqual(['€49.47/mo', '$373.65/mo']);
    expect(r.hetznerHourly).toBe('€0.023/h per VM');
    expect(r.doc.querySelector('[data-ah-model="rent-vms"]')!.getAttribute('value')).toBe('3');
    // Another tier: Ultra's CX43, no volume, at 8 h/day, 1 VM: 0.0264 x 243.3;
    // AWS t3.xlarge 0.167 x 243.3 + 97 GB x 0.08.
    state = input(
      input(act(state, 'tier:antigravity-ultra'), 'rent-hours', '8')!,
      'rent-vms',
      '1',
    )!;
    r = rent(state);
    expect([r.hetzner, r.aws]).toEqual(['€6.42/mo', '$48.40/mo']);
    expect(r.doc.querySelector('.ahcf-tierbox')!.textContent).not.toContain('GB volume');
  });

  it('holds the inputs to their bounds and ignores an emptied or non-numeric field', () => {
    const s = workspaceState();
    expect(input(s, 'rent-hours', '30')!.rentHours).toBe(24);
    expect(input(s, 'rent-hours', '0')!.rentHours).toBe(1);
    expect(input(s, 'rent-hours', '2.6')!.rentHours).toBe(3);
    expect(input(s, 'rent-vms', '1000')!.rentVms).toBe(100);
    expect(input(s, 'rent-vms', '')).toBeNull();
    expect(input(s, 'rent-vms', 'many')).toBeNull();
    // An unchanged value pushes no frame.
    expect(input(s, 'rent-hours', '8')).toBeNull();
  });

  it("prints each tier's LLM billing and limits, and nothing for a tier without them", () => {
    const billingOf = (id: string) =>
      dom(renderWeb(act(workspaceState(), `tier:${id}`))).querySelector('.ahcf-billing')
        ?.textContent ?? '';
    expect(billingOf('antigravity-ultra')).toContain('midnight PT');
    expect(billingOf('antigravity-ultra')).toContain('BYOK Gemini API keys do not apply');
    expect(billingOf('claude-code-web')).toContain('~5 min setup-script cap');
    expect(billingOf('codex-plus')).toContain('~1–30 min');
    expect(billingOf('codex-pro')).toContain('No separate VM fee');
    expect(billingOf('cursor-cloud')).toContain('~8 concurrent agents on Pro');
    expect(billingOf('cursor-cloud')).toContain('purged after 30 days idle');
    expect(billingOf('cursor-cloud')).toContain('pre-warm builds free');
    expect(billingOf('cursor-cloud')).toContain('Grok Build');
    expect(billingOf('copilot-default')).toContain(
      'GitHub Actions minutes: free on public repositories',
    );
    expect(billingOf('copilot-default')).toContain('premium requests');
    const custom = workspaceState({
      tiers: [{ id: 'mine', name: 'Mine', vcpu: 4, ramGiB: 8, diskGiB: 50 }],
    });
    const doc = dom(renderWeb(custom));
    expect(doc.querySelector('.ahcf-tierbox')).not.toBeNull();
    expect(doc.querySelector('.ahcf-billing')).toBeNull();
  });
});

describe('frame size', () => {
  it('a 400-repository workspace stays within the per-frame budget, drawing PAGE_ROWS rows at a time', () => {
    const base = fixtureRecords();
    const many = Array.from({ length: 400 }, (_, i) => ({
      ...base[i % base.length]!,
      repo: `repository-number-${i}`,
      scope: 'workspace',
    }));
    const rows = [...viewsOf(many).values()].map(v => rowOf(v, null, SETTINGS, NOW));
    expect(rows).toHaveLength(400);
    let state = panelState({ tiers: DEFAULT_TIERS, rows, expanded: rows[0]!.key });
    const bytes = () => Buffer.byteLength(renderWeb(state), 'utf8');
    expect(bytes()).toBeLessThan(DEFAULT_BUDGET.maxFrameBytes);
    expect(rowKeys(dom(renderWeb(state)))).toHaveLength(PAGE_ROWS);
    // "Show more" adds a page; the rest stay reachable through the filters and the search.
    state = act(state, 'more:all');
    expect(rowKeys(dom(renderWeb(state)))).toHaveLength(2 * PAGE_ROWS);
    state = reduceEvent(state, { type: 'input', name: 'search', value: 'number-399' })!;
    expect(rowKeys(dom(renderWeb(state)))).toEqual(['workspace:repository-number-399']);
  });
});

/** SGR sequences (ESC [ ... m), matched without a control character in a regex literal. */
const SGR = new RegExp(`${String.fromCharCode(27)}\\[[0-9;]*m`, 'g');

describe('TUI rendering', () => {
  const visibleWidth = (line: string) => [...line.replace(SGR, '')].length;

  it('fits every line in the box, wide and narrow, and lists the most constrained first', () => {
    const state = workspaceState();
    for (const box of [
      { cols: 118, rows: 6 },
      { cols: 78, rows: 6 },
      { cols: 58, rows: 6 },
      { cols: 40, rows: 3 },
      { cols: 10, rows: 1 },
    ]) {
      const lines = renderTui(state, box).split('\r\n');
      expect(lines.length, JSON.stringify(box)).toBeLessThanOrEqual(box.rows);
      for (const l of lines)
        expect(visibleWidth(l), `${JSON.stringify(box)}: ${l}`).toBeLessThanOrEqual(box.cols);
    }
    const wide = renderTui(state, { cols: 118, rows: 6 }).replace(SGR, '').split('\r\n');
    expect(wide[0]).toMatch(
      /^Cloud fit {2}7 repos · Claude Code Web · refreshed 2026-12-16 00:00 UTC/,
    );
    expect(wide[1]).toContain('NO-FIT 1');
    expect(wide[1]).toContain('measure 2');
    expect(wide[2]).toBe('4 vCPU · 16 GiB RAM, no swap · 30 GiB disk');
    expect(wide[3]).toMatch(/^NO-FIT +gamma-app/);
    expect(wide[5]).toMatch(/^\+5 more/);
    // Narrow: counts only, no repository line.
    const narrow = renderTui(state, { cols: WIDE_MIN_COLS - 1, rows: 6 });
    expect(narrow).not.toContain('gamma-app');
    expect(narrow).toContain('NO-FIT');
  });

  it("prints the selected tier's hardware when space permits, and follows the tier", () => {
    const ultra = act(workspaceState(), 'tier:antigravity-ultra');
    const line = '4 vCPU · 15 GiB RAM + 7 GiB swap · 90 GiB disk · free root overlay';
    const at = (state: PanelState, box: { cols: number; rows: number }) =>
      renderTui(state, box).replace(SGR, '').split('\r\n');
    expect(at(ultra, { cols: 118, rows: 6 })[2]).toBe(line);
    // Narrow: the note goes first, then the line is cut to the box.
    expect(at(ultra, { cols: 40, rows: 3 })[2]).toBe('4 vCPU · 15 GiB RAM + 7 GiB swap · 90 G…');
    expect(at(ultra, { cols: 58, rows: 3 })[2]).toBe(
      '4 vCPU · 15 GiB RAM + 7 GiB swap · 90 GiB disk',
    );
    // No room: a wide box keeps its repository lines, a two-line box its counts.
    expect(at(ultra, { cols: 118, rows: 4 }).join('\n')).not.toContain('vCPU');
    expect(at(ultra, { cols: 40, rows: 2 }).join('\n')).not.toContain('vCPU');
    expect(at(act(ultra, 'tier:cursor-cloud'), { cols: 118, rows: 6 })[2]).toBe(
      '4 vCPU · 15.6 GiB RAM, no swap · 247 GiB disk · free at the 2026-12-15 probe',
    );
  });

  it('summarises the rental cost under the hardware when the box has room', () => {
    const plain = (state: PanelState, box: { cols: number; rows: number }) =>
      renderTui(state, box).replace(SGR, '').split('\r\n');
    let state = workspaceState();
    const tall = plain(state, { cols: 118, rows: 8 });
    expect(tall[2]).toBe('4 vCPU · 16 GiB RAM, no swap · 30 GiB disk');
    expect(tall[3]).toBe(
      `rent 8 h/day × 1: Hetzner CX43 €6.42/mo · AWS t3.xlarge $43.28/mo (${PRICED_ON})`,
    );
    expect(tall[4]).toMatch(/^NO-FIT +gamma-app/);
    state = reduceEvent(state, { type: 'input', name: 'rent-vms', value: '3' })!;
    state = reduceEvent(state, { type: 'input', name: 'rent-hours', value: '24' })!;
    expect(plain(state, { cols: 118, rows: 8 })[3]).toContain(
      'rent 24 h/day × 3: Hetzner CX43 €49.47/mo · AWS t3.xlarge $373.65/mo',
    );
    // Narrow: without the plans; a 6-row wide box keeps its repository lines instead.
    expect(plain(state, { cols: 58, rows: 4 })[3]).toBe(
      'rent 24 h/day × 3: Hetzner €49.47/mo · AWS $373.65/mo',
    );
    expect(plain(state, { cols: 118, rows: 6 }).join('\n')).not.toContain('rent ');
  });

  it('strips control characters from names, so no escape sequence is injected', () => {
    const records = fixtureRecords().slice(0, 1);
    const evil = { ...records[0]!, repo: 'evil\u001b[2J\u001b]0;pwned\u0007', scope: '' };
    const rows = [...viewsOf([evil]).values()].map(v => rowOf(v, null, SETTINGS, NOW));
    const frame = renderTui(panelState({ tiers: DEFAULT_TIERS, rows }), { cols: 118, rows: 6 });
    expect(frame).toContain('evil[2J]0;pwned');
    expect(frame).not.toContain('\u001b[2J');
    expect(frame).not.toContain('\u0007');
  });
});

describe('inbox items', () => {
  it('raises over-target for a target tier, a regression, and one needs-measurement summary', () => {
    const items = inboxItems(workspaceState());
    expect(items.map(i => [i.id, i.kind, i.urgency])).toEqual([
      ['over-target:main:gamma-app', 'cloud-fit.over-target', 'normal'],
      ['regressed:delta-docs', 'cloud-fit.regressed', 'low'],
      ['needs-measurement', 'cloud-fit.needs-measurement', 'low'],
    ]);
    const [over, grew, need] = items;
    expect(over!.title).toBe('gamma-app does not fit Claude Code Web: disk 36.0 GiB of 30.0 GiB');
    expect(grew!.title).toBe('delta-docs grew: test memory peak +22 percent since eeeeeeeeeeee');
    expect(grew!.actions).toEqual([
      {
        id: 'open',
        label: 'Open repository',
        kind: 'open',
        href: 'https://github.com/example/delta-docs',
      },
    ]);
    expect(need!.title).toBe('2 repositories need a cloud-fit measurement (1 stale, 1 unmeasured)');
    expect(need!.body).toContain('Stale: delta-docs.');
    expect(need!.body).toContain('Unmeasured: omega-new.');
    for (const i of items) {
      expect(i.title).not.toMatch(/[&<>"']/);
      expect(i.title.length).toBeLessThanOrEqual(120);
    }
  });

  it('raises nothing for a fresh, fitting workspace without target tiers, and retracts what cleared', () => {
    const fresh = workspaceState(
      { targetTiers: [] },
      {
        'delta-docs': {
          branch: 'main',
          behind: new Map([
            ['e'.repeat(40), 1],
            ['f'.repeat(40), 0],
          ]),
        },
      },
    );
    // Only the unmeasured repository and the regression remain.
    expect(inboxItems(fresh).map(i => i.id)).toEqual(['regressed:delta-docs', 'needs-measurement']);
    const first = inboxChanges(new Map(), inboxItems(workspaceState()));
    expect(first.upserts).toHaveLength(3);
    expect(first.retracts).toEqual([]);
    // Unchanged items are not sent again; a cleared one is retracted by id.
    const again = inboxChanges(first.held, inboxItems(fresh));
    expect(again.upserts.map(i => i.id)).toEqual(['needs-measurement']);
    expect(again.retracts).toEqual(['over-target:main:gamma-app']);
  });
});
