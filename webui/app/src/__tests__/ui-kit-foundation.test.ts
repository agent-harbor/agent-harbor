/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The UI kit's shared foundation (specs/Design-System/UI-Kit.md; plan
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M1). The plan's
 * named tests, each a `describe` here:
 *
 * - "ui-kit bridge completeness": every row of the bridge resolves in every
 *   theme of the registry, and every kit token the kit reads has a row;
 * - "ui-kit defaults do not drift": the committed builds equal a fresh build
 *   from the kit source and app.css;
 * - "ui-kit kit css reads kit tokens only": the kit names no WebUI token and
 *   no colour literal outside the generated defaults (and the bridge rule);
 * - "ui-kit tone contrast": a tone's word on its tint, and the action's
 *   label on its fill, meet THM-6 in every theme.
 *
 * The two that need a browser ("ui-kit scoped build does not leak", "ui-kit
 * catalog visual snapshots") are webui/app/scripts/ui-kit-visual-check.ts,
 * run by `just test-ui-kit-visual`; the structural half of the leak guard
 * (no selector of the scoped build matches outside `.ah-kit`) is here too.
 */

import { spawnSync } from 'node:child_process';
import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';

import { THEMES, type ThemeInfo } from '@agent-harbor/webui-shared/lib/themes';
import { feedbackInitTheme } from '@agent-harbor/webui-shared/lib/feedback-postmessage';
import {
  UI_KIT_TOKENS,
  UI_KIT_TONE_STATES,
  uiKitTokensFor,
} from '@agent-harbor/webui-shared/lib/ui-kit-tokens';

import {
  KIT_ROOT,
  buildDocument,
  documentDefaults,
  kitTokenViolations,
  parseNodes,
  resolveKitTokens,
  resolveVars,
  scopeSelector,
  splitTopLevel,
  stripComments,
  themeTokens,
  tokensDeclared,
  tokensRead,
} from '../../scripts/ui-kit/build';
import { UI_KIT_BUILT, UI_KIT_SOURCE, freshBuilds } from '../../scripts/build-ui-kit';
import { UI_KIT_CATALOG_HTML } from '../stories/design-system/ui-kit-catalog';
import {
  CHART_LIMITS,
  drawDeclaredCharts,
  parseChartSpec,
  seriesColor,
} from '../../../../assets/ui-kit/ah-chart.js';

const APP_CSS = readFileSync(resolve(__dirname, '../app.css'), 'utf8');
const SOURCE = readFileSync(UI_KIT_SOURCE, 'utf8');
const DOCUMENT_BUILD = readFileSync(join(UI_KIT_BUILT, 'ah-ui-kit.css'), 'utf8');
const SCOPED_BUILD = readFileSync(join(UI_KIT_BUILT, 'ah-ui-kit.scoped.css'), 'utf8');

/**
 * Kit variables an author may set on an element, read with a fallback, so
 * they need no bridge row: a grid's column minimum and a compared frame's
 * aspect ratio.
 */
const AUTHOR_KNOBS = new Set(['--ah-grid-min', '--ah-aspect']);

/** Each `[kit, host]` row of `table` that does not resolve in a theme, as a message. */
function bridgeProblems(
  table: Readonly<Record<string, string>>,
  themes: readonly Pick<ThemeInfo, 'id' | 'base'>[],
): string[] {
  const problems: string[] = [];
  for (const theme of themes) {
    const tokens = themeTokens(APP_CSS, theme);
    for (const [kit, host] of Object.entries(table)) {
      try {
        if (!resolveVars(tokens, `var(${host})`).trim()) {
          problems.push(`${kit} → ${host} is empty in ${theme.id}`);
        }
      } catch (error) {
        problems.push(`${kit} → ${host} in ${theme.id}: ${(error as Error).message}`);
      }
    }
  }
  return problems;
}

/** Kit tokens the source reads that neither the bridge nor the source itself defines. */
function unbridgedReads(table: Readonly<Record<string, string>>): string[] {
  const defined = new Set([...Object.keys(table), '--ah-page', ...tokensDeclared(SOURCE)]);
  return [...tokensRead(SOURCE)].filter(name => !defined.has(name) && !AUTHOR_KNOBS.has(name));
}

describe('ui-kit bridge completeness', () => {
  it('covers every theme of the registry and a real vocabulary (anti-vacuity)', () => {
    const themeBlocks = [...APP_CSS.matchAll(/:root\[data-theme='([\w-]+)'\]/g)].map(m => m[1]);
    expect(THEMES.length).toBeGreaterThanOrEqual(11);
    // Every non-base theme of the registry has its block in app.css.
    for (const theme of THEMES.filter(t => t.id !== 'dark' && t.id !== 'light')) {
      expect(themeBlocks).toContain(theme.id);
    }
    expect(tokensRead(SOURCE).size).toBeGreaterThanOrEqual(40);
    expect(Object.keys(UI_KIT_TOKENS).length).toBeGreaterThanOrEqual(50);
  });

  it('every row resolves to a value in every theme', () => {
    for (const context of ['feedback', 'panel', 'route'] as const) {
      expect(bridgeProblems(uiKitTokensFor(context), THEMES)).toEqual([]);
    }
  });

  it('every kit token the kit reads has a row (or is declared by the kit)', () => {
    expect(unbridgedReads(UI_KIT_TOKENS)).toEqual([]);
  });

  it('has a tone pair for each of the nine states', () => {
    for (const state of UI_KIT_TONE_STATES) {
      expect(UI_KIT_TOKENS[`--ah-tone-${state}`]).toBe(`--status-${state}`);
      expect(UI_KIT_TOKENS[`--ah-tone-${state}-text`]).toBe(`--status-${state}-text`);
    }
  });

  it('negative control: a row naming an undefined token is reported by name', () => {
    const problems = bridgeProblems({ '--ah-x': '--no-such-token' }, [
      { id: 'dark', base: 'dark' },
    ]);
    expect(problems).toHaveLength(1);
    expect(problems[0]).toContain('--ah-x');
  });

  it('falsifier: a table without --ah-tone-queued leaves a read without a row', () => {
    const { ['--ah-tone-queued']: _dropped, ...mutated } = UI_KIT_TOKENS;
    expect(unbridgedReads(mutated)).toEqual(['--ah-tone-queued']);
  });
});

describe('ui-kit defaults do not drift', () => {
  it('the committed builds equal a fresh build (run `just ui-kit-build`)', () => {
    const fresh = freshBuilds();
    expect(DOCUMENT_BUILD).toBe(fresh['ah-ui-kit.css']);
    expect(SCOPED_BUILD).toBe(fresh['ah-ui-kit.scoped.css']);
  });

  it('the defaults are the Dark and Light themes resolved through the bridge', () => {
    const dark = resolveKitTokens(APP_CSS, { id: 'dark', base: 'dark' }, 'feedback');
    const light = resolveKitTokens(APP_CSS, { id: 'light', base: 'light' }, 'feedback');
    // The control edge the hand-copied kit had drifted on (#56688f).
    expect(dark['--ah-border']).toBe(
      themeTokens(APP_CSS, { id: 'dark', base: 'dark' })['--border-interactive'],
    );
    for (const [name, value] of Object.entries(dark)) {
      expect(DOCUMENT_BUILD).toContain(`  ${name}: ${value};`);
    }
    for (const [name, value] of Object.entries(light)) {
      expect(DOCUMENT_BUILD).toContain(`  ${name}: ${value};`);
    }
  });

  it('falsifier: a changed control edge in app.css changes the build', () => {
    const edge = /(--border-interactive:\s*)(#[0-9a-f]{6})/i.exec(APP_CSS);
    expect(edge).not.toBeNull();
    const mutated = APP_CSS.replace(edge![0], `${edge![1]}#123456`);
    expect(buildDocument(SOURCE, mutated)).not.toBe(DOCUMENT_BUILD);
  });
});

describe('ui-kit kit css reads kit tokens only', () => {
  it('the source names no WebUI token and no colour literal', () => {
    expect(kitTokenViolations(SOURCE)).toEqual([]);
  });

  it('the document build has literals only in its generated defaults', () => {
    const defaults = documentDefaults(APP_CSS);
    const at = DOCUMENT_BUILD.indexOf(defaults);
    expect(at).toBeGreaterThan(0);
    expect(kitTokenViolations(DOCUMENT_BUILD.slice(at + defaults.length))).toEqual([]);
  });

  it('negative control: the generated defaults are exempt, and their literals are seen', () => {
    expect(kitTokenViolations(documentDefaults(APP_CSS)).length).toBeGreaterThan(20);
  });

  it('the scoped build names WebUI tokens only in its bridge rule', () => {
    const layer = parseNodes(stripComments(SCOPED_BUILD)).find(n => n.kind === 'block');
    expect(layer && layer.kind === 'block' && layer.prelude).toBe('@layer ah-kit');
    const rules = parseNodes(layer!.kind === 'block' ? layer!.body : '');
    const [bridge, ...rest] = rules;
    expect(bridge!.kind === 'block' && bridge!.prelude).toBe(KIT_ROOT);
    const restText = rest
      .map(n => (n.kind === 'block' ? `${n.prelude}{${n.body}}` : n.text))
      .join('\n');
    expect(kitTokenViolations(restText)).toEqual([]);
  });
});

// ------------------------------------------------------- tone contrast --

type Rgb = [number, number, number];

function parseOpaque(value: string): Rgb {
  const v = value.trim().toLowerCase();
  let m = /^#([0-9a-f]{3})$/.exec(v);
  if (m) return [...m[1]!].map(c => parseInt(c + c, 16)) as Rgb;
  m = /^#([0-9a-f]{6})(ff)?$/.exec(v);
  if (m) return [0, 2, 4].map(i => parseInt(m![1]!.slice(i, i + 2), 16)) as Rgb;
  m = /^rgba?\(\s*([\d.]+)[\s,]+([\d.]+)[\s,]+([\d.]+)\s*(?:[,/]\s*(1|100%))?\s*\)$/.exec(v);
  if (m) return [Number(m[1]), Number(m[2]), Number(m[3])];
  throw new Error(`not an opaque colour: ${value}`);
}

const channel = (c: number) => {
  const s = c / 255;
  return s <= 0.04045 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
};
const luminance = ([r, g, b]: Rgb) =>
  0.2126 * channel(r) + 0.7152 * channel(g) + 0.0722 * channel(b);
function contrast(a: Rgb, b: Rgb): number {
  const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x) as [number, number];
  return (hi + 0.05) / (lo + 0.05);
}

/**
 * `color-mix(in oklab, <tone> var(--ah-tint), transparent)` over a surface:
 * the mix is the tone at that alpha (premultiplied interpolation with transparent keeps
 * the hue), composited over the surface in sRGB.
 */
const TINT = (() => {
  const m = /--ah-tint:\s*([\d.]+)%/.exec(SOURCE);
  if (!m) throw new Error('the kit source declares no --ah-tint');
  return Number(m[1]) / 100;
})();
const tintOver = (tone: Rgb, surface: Rgb): Rgb =>
  tone.map((c, i) => Math.round(TINT * c + (1 - TINT) * surface[i]!)) as Rgb;

/** The surfaces kit content sits on: each context's page and a card inside it. */
const KIT_SURFACES = [
  '--surface-card',
  '--surface-popup',
  '--surface-section',
  '--surface-elevated',
];

describe('ui-kit tone contrast', () => {
  it.each(THEMES.map(theme => [theme.id, theme] as const))('%s', (_id, theme) => {
    const host = themeTokens(APP_CSS, theme);
    const kit = resolveKitTokens(APP_CSS, theme, 'feedback');
    const failures: string[] = [];
    let checked = 0;
    for (const surfaceName of KIT_SURFACES) {
      const surface = parseOpaque(resolveVars(host, `var(${surfaceName})`));
      for (const state of UI_KIT_TONE_STATES) {
        const ink = parseOpaque(kit[`--ah-tone-${state}-text`]!);
        const tint = tintOver(parseOpaque(kit[`--ah-tone-${state}`]!), surface);
        for (const [what, ratio] of [
          [`${state} word on its tint over ${surfaceName}`, contrast(ink, tint)],
          [`${state} word on ${surfaceName}`, contrast(ink, surface)],
        ] as const) {
          checked++;
          if (ratio < 4.5) failures.push(`${what}: ${ratio.toFixed(2)}`);
        }
      }
    }
    const label = parseOpaque(kit['--ah-action-text']!);
    for (const fill of ['--ah-action', '--ah-action-hover']) {
      checked++;
      const ratio = contrast(label, parseOpaque(kit[fill]!));
      if (ratio < 4.5) failures.push(`action label on ${fill}: ${ratio.toFixed(2)}`);
    }
    expect(checked).toBe(KIT_SURFACES.length * UI_KIT_TONE_STATES.length * 2 + 2);
    expect(failures).toEqual([]);
  });
});

// ------------------------------------------------ the scoped build's reach --

/** Every style rule's selectors in a build, through @layer/@media/@supports. */
function selectorsOf(css: string): string[] {
  const out: string[] = [];
  const walk = (text: string) => {
    for (const node of parseNodes(text)) {
      if (node.kind !== 'block') continue;
      if (/^@(layer|media|supports|container)\b/.test(node.prelude)) walk(node.body);
      else if (!node.prelude.startsWith('@')) out.push(...splitTopLevel(node.prelude));
    }
  };
  walk(stripComments(css));
  return out;
}

describe('ui-kit scoped build stays inside .ah-kit (structure)', () => {
  const selectors = selectorsOf(SCOPED_BUILD);

  it('scopes every selector of the build', () => {
    expect(selectors.length).toBeGreaterThan(150);
    expect(selectors.filter(s => !s.includes('.ah-kit'))).toEqual([]);
  });

  it('matches nothing outside a kit root, and plenty inside one', () => {
    const dom = new JSDOM(
      `<body><main>${UI_KIT_CATALOG_HTML}</main><section class="ah-kit">${UI_KIT_CATALOG_HTML}</section></body>`,
    );
    const { document } = dom.window;
    let inside = 0;
    const outside: string[] = [];
    for (const selector of selectors) {
      // Pseudo-elements and user-action states cannot be queried; their
      // element part can.
      const queryable = selector
        .replace(/::[\w-]+.*$/, '')
        .replace(/:(hover|focus-visible)\b/g, '');
      let matched: Element[];
      try {
        matched = [...document.querySelectorAll(queryable)];
      } catch {
        continue;
      }
      for (const el of matched) {
        if (el.closest('.ah-kit')) inside++;
        else outside.push(`${selector} → <${el.tagName.toLowerCase()}>`);
      }
    }
    expect(outside).toEqual([]);
    expect(inside).toBeGreaterThan(200);
  });

  it('confines a class rule so the kit root itself may carry it', () => {
    expect(scopeSelector('.ah-panel')).toBe('.ah-panel:where(.ah-kit, .ah-kit *)');
    expect(scopeSelector('input::placeholder')).toBe(
      'input:where(.ah-kit, .ah-kit *)::placeholder',
    );
    expect(scopeSelector(':root')).toBe(':where(.ah-kit)');
    expect(scopeSelector('.ah-table th[aria-sort] > button')).toBe(
      '.ah-table:where(.ah-kit, .ah-kit *) th[aria-sort] > button',
    );
  });
});

// ---------------------------------------------------- the catalog's reach --

describe('ui-kit catalog covers the foundation', () => {
  it('uses every class the kit source defines (charts drawn)', () => {
    const dom = new JSDOM(`<body><section class="ah-kit">${UI_KIT_CATALOG_HTML}</section></body>`);
    expect(drawDeclaredCharts(dom.window.document.body)).toBe(1);
    const used = new Set(
      [...dom.window.document.querySelectorAll('[class]')].flatMap(el => [...el.classList]),
    );
    const defined = new Set([...stripComments(SOURCE).matchAll(/\.(ah-[\w-]+)/g)].map(m => m[1]!));
    expect(defined.size).toBeGreaterThan(30);
    expect([...defined].filter(name => !used.has(name))).toEqual([]);
  });
});

// ------------------------------------------------------- the chart module --

describe('ui-kit chart module', () => {
  const figure = (spec: string) =>
    new JSDOM(
      `<body><figure data-ah-chart='${spec}'><figcaption>caption</figcaption></figure></body>`,
    ).window.document;

  it('draws a declared chart before its caption, in the kit palette', () => {
    const doc = figure(
      '{"type":"bar","x":["a","b"],"series":[{"name":"s","values":[1,2]},{"name":"t","values":[2,1]}]}',
    );
    expect(drawDeclaredCharts(doc.body)).toBe(1);
    const fig = doc.querySelector('figure')!;
    expect(fig.querySelector('svg[role="img"]')).not.toBeNull();
    expect(fig.querySelectorAll('rect')).toHaveLength(4);
    expect(fig.lastElementChild!.tagName).toBe('FIGCAPTION');
    expect(fig.querySelector('rect')!.getAttribute('style')).toBe('fill: var(--ah-chart-1)');
  });

  it('places labels as text: markup in a spec creates no element', () => {
    const doc = figure(
      JSON.stringify({
        title: '<img src=x onerror=alert(1)>',
        x: [1, 2],
        xLabel: '<script>alert(1)</script>',
        series: [{ name: '<b>bold</b>', values: [1, 2] }],
        markers: [{ x: 1, label: '<iframe>' }],
      }).replace(/'/g, '&#39;'),
    );
    expect(drawDeclaredCharts(doc.body)).toBe(1);
    expect(doc.querySelectorAll('img, script, b, iframe')).toHaveLength(0);
    expect(doc.body.textContent).toContain('<script>alert(1)</script>');
  });

  it('leaves the figure untouched for a malformed, invalid or oversized spec', () => {
    const oversized = JSON.stringify({
      series: [{ values: [1] }],
      pad: 'x'.repeat(CHART_LIMITS.bytes),
    });
    for (const spec of [
      '{not json',
      '{"type":"pie","series":[]}',
      '{"series":[{"values":["1"]}]}',
      oversized,
    ]) {
      const doc = figure(spec);
      const before = doc.body.innerHTML;
      expect(drawDeclaredCharts(doc.body)).toBe(0);
      expect(doc.body.innerHTML).toBe(before);
    }
    expect(parseChartSpec('{"series":[]}')).not.toBeNull();
  });

  it('accepts only a tone, a kit token or a hex colour for a series', () => {
    expect(seriesColor(0, { tone: 'success' })).toBe('var(--ah-tone-success)');
    expect(seriesColor(1, { color: '#ff8800' })).toBe('#ff8800');
    expect(seriesColor(2, { color: 'var(--ah-brand)' })).toBe('var(--ah-brand)');
    expect(seriesColor(0, { color: 'red; background: url(https://x)' })).toBe('var(--ah-chart-1)');
  });
});

// -------------------------------------- the feedback kit's view of the bridge --

describe('the feedback kit reads the one bridge', () => {
  it('a question form is sent every token of UI_KIT_TOKENS, resolved in the host theme', () => {
    const { window } = new JSDOM(
      '<!doctype html><html class="light" data-theme="daylight"></html>',
    );
    const root = window.document.documentElement;
    const bridge = uiKitTokensFor('feedback');
    // jsdom resolves no stylesheet: each host token is set on the root, as a theme does.
    Object.values(bridge).forEach((host, i) =>
      root.style.setProperty(host, `#${String(i).padStart(6, '0')}`),
    );
    const sent = feedbackInitTheme(root);
    expect(sent.theme).toBe('light');
    expect(sent.themeId).toBe('daylight');
    expect(Object.keys(sent.tokens!).sort()).toEqual(Object.keys(bridge).sort());
    for (const [kit, host] of Object.entries(bridge)) {
      expect(sent.tokens![kit]).toBe(root.style.getPropertyValue(host));
    }
  });
});

/**
 * The Nix WebUI build (nix/webui-csr.nix) assembles its own source tree, and
 * repo-root `assets/` is not a yarn workspace member, so a kit file the WebUI
 * imports but that tree omits builds everywhere except inside Nix. Guard it
 * here too, so `just test-ui-kit` fails as soon as a kit change outruns it.
 */
describe('ui-kit assets reach the Nix WebUI build', () => {
  const repoRoot = resolve(UI_KIT_BUILT, '../../..');

  it('copies the whole assets/ui-kit directory into the build source', () => {
    // The whole directory, not a file list: kit files added later (new
    // stylesheets, modules) are then covered without touching the Nix file.
    const nix = readFileSync(join(repoRoot, 'nix/webui-csr.nix'), 'utf8');
    expect(nix).toMatch(/cp -a \$\{\.\.\/assets\/ui-kit\} "\$out\/assets\/ui-kit"/);
  });

  it('satisfies tests/webui-csr-assets-contract for every WebUI assets import', () => {
    const run = spawnSync('bash', [join(repoRoot, 'tests/webui-csr-assets-contract')], {
      encoding: 'utf8',
    });
    // Anti-vacuity: the contract must have seen at least one ui-kit import.
    expect(run.stdout).toMatch(/ok: assets\/ui-kit\//);
    expect(run.stderr).toBe('');
    expect(run.status).toBe(0);
  });
});
