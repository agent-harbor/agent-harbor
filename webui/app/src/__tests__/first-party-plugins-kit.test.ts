/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * "first-party plugins use the kit" (plan
 * milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M4; spec
 * specs/Design-System/UI-Kit.md § Guards, "First-party pages use the kit"):
 * the web output of every plugin under js-libs/plugin-host/plugins carries no
 * colour literal and no raw WebUI token, in its `<style>` block, its `style`
 * attributes or a presentational colour attribute; its styles read `--ah-*`
 * tokens only.
 *
 * Every plugin directory is scanned. A plugin with a `render-web.mjs` is
 * rendered over every panel state its Storybook fixtures export (the states
 * the stories show and the operator reviews); any other plugin is activated
 * with a context that records the frames it pushes. A plugin directory whose
 * web output the test cannot reach fails the test, so a new first-party
 * plugin cannot slip past the guard.
 *
 * Writes its log to target/test-logs/first-party-plugins-kit/ and names it on
 * failure.
 */

import {
  appendFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  readdirSync,
  statSync,
  writeFileSync,
} from 'node:fs';
import { join, resolve } from 'node:path';

import { JSDOM } from 'jsdom';
import { afterAll, describe, expect, it } from 'vitest';

import { kitTokenViolations } from '../../scripts/ui-kit/build';
import * as cloudFitFixtures from '../stories/cloud-fit-monitor/fixtures';
import * as promotionFixtures from '../stories/promotion-monitor/fixtures';

const ROOT = resolve(__dirname, '../../../..');
const PLUGINS = join(ROOT, 'js-libs/plugin-host/plugins');
const LOG_DIR = join(ROOT, 'target/test-logs/first-party-plugins-kit');
mkdirSync(LOG_DIR, { recursive: true });
const LOG = join(LOG_DIR, `first-party-plugins-kit-${process.pid}.log`);
writeFileSync(LOG, '');
const log = (line: string) => appendFileSync(LOG, `${line}\n`);
let failed = false;
afterAll(() => {
  if (failed) console.error(`first-party plugins kit log: ${LOG} (${statSync(LOG).size} bytes)`);
});

/** Presentational attributes that take a colour (SVG and legacy HTML). */
const COLOUR_ATTRIBUTES = [
  'fill',
  'stroke',
  'color',
  'bgcolor',
  'stop-color',
  'flood-color',
  'lighting-color',
];

/**
 * Every colour literal and raw WebUI token in a web fragment: in each
 * `<style>` block and `style` attribute (through the kit's own checker,
 * `kitTokenViolations`), and in each presentational colour attribute, whose
 * value may only be `none`, `currentColor` or a kit token.
 */
function fragmentViolations(html: string): string[] {
  const doc = new JSDOM(`<!doctype html><body>${html}</body>`).window.document;
  const found: string[] = [];
  for (const style of doc.querySelectorAll('style')) {
    found.push(...kitTokenViolations(style.textContent ?? '').map(v => `<style>: ${v}`));
  }
  for (const el of doc.querySelectorAll('[style]')) {
    const css = el.getAttribute('style') ?? '';
    found.push(...kitTokenViolations(css).map(v => `style="${css}": ${v}`));
  }
  for (const attr of COLOUR_ATTRIBUTES) {
    for (const el of doc.querySelectorAll(`[${attr}]`)) {
      const value = (el.getAttribute(attr) ?? '').trim();
      if (/^(none|currentcolor|var\(\s*--ah-[\w-]+\s*\))$/i.test(value)) continue;
      found.push(`${attr}="${value}" on <${el.tagName.toLowerCase()}>`);
    }
  }
  return found;
}

/** The panel states a fixtures module exports (every exported object with `rows`). */
function statesOf(module: Record<string, unknown>): Array<[string, unknown]> {
  return Object.entries(module).filter(
    ([, v]) => v !== null && typeof v === 'object' && Array.isArray((v as { rows?: unknown }).rows),
  );
}

/** The fixtures of each plugin rendered through `renderWeb`. */
const FIXTURES: Record<string, Record<string, unknown>> = {
  'promotion-monitor': promotionFixtures,
  'cloud-fit-monitor': cloudFitFixtures,
};

/** The plugins whose panels are migrated to the kit (their fragments opt in). */
const MIGRATED = ['promotion-monitor', 'cloud-fit-monitor'];

interface Scanned {
  plugin: string;
  fragments: Array<{ name: string; html: string }>;
}

/**
 * The web frames a plugin with no `render-web.mjs` pushes when activated with
 * a recording context (a reference plugin such as hello-panel).
 */
async function activatedFrames(dir: string, main: string): Promise<string[]> {
  const mod = (await import(/* @vite-ignore */ join(dir, main))) as {
    activate?: (ctx: unknown) => unknown;
  };
  if (typeof mod.activate !== 'function') return [];
  const frames: string[] = [];
  const ctx = new Proxy(
    {
      clock: { seed: 0, nowMs: 0, nowIso: '1970-01-01T00:00:00Z' },
      registerPanel: (p: { id: string }) => `${p.id}`,
      pushWebFrame: (_id: string, html: string) => frames.push(html),
    } as Record<string, unknown>,
    { get: (target, key: string) => (key in target ? target[key] : () => undefined) },
  );
  await mod.activate(ctx);
  return frames;
}

/** Every plugin directory's web fragments. */
async function scanAll(): Promise<Scanned[]> {
  const out: Scanned[] = [];
  for (const name of readdirSync(PLUGINS).sort()) {
    const dir = join(PLUGINS, name);
    const manifestPath = join(dir, 'ah-plugin.json');
    if (!existsSync(manifestPath)) continue;
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as {
      main: string;
      surfaces?: string[];
    };
    if (manifest.surfaces && !manifest.surfaces.includes('web')) continue;
    const fragments: Scanned['fragments'] = [];
    if (existsSync(join(dir, 'render-web.mjs'))) {
      const fixtures = FIXTURES[name];
      if (!fixtures)
        throw new Error(
          `plugin ${name} has a renderWeb but no fixtures here: add them to FIXTURES`,
        );
      const { renderWeb } = (await import(/* @vite-ignore */ join(dir, 'render-web.mjs'))) as {
        renderWeb: (state: unknown) => string;
      };
      for (const [stateName, state] of statesOf(fixtures)) {
        fragments.push({ name: stateName, html: renderWeb(state) });
      }
    } else {
      (await activatedFrames(dir, manifest.main)).forEach((html, i) =>
        fragments.push({ name: `frame ${i}`, html }),
      );
    }
    out.push({ plugin: name, fragments });
  }
  return out;
}

const scanned = await scanAll();

describe('first-party plugins use the kit', () => {
  it('first-party plugins use the kit: no colour literal and no raw WebUI token in any web fragment', () => {
    try {
      let declarations = 0;
      const violations: string[] = [];
      for (const { plugin, fragments } of scanned) {
        log(`${plugin}: ${fragments.length} fragments`);
        for (const f of fragments) {
          const v = fragmentViolations(f.html);
          violations.push(...v.map(x => `${plugin} ${f.name}: ${x}`));
          declarations += (f.html.match(/<style>[\s\S]*?<\/style>/g) ?? [])
            .join('')
            .split(/[;{]/)
            .filter(d => /^\s*-{0,2}[a-z][\w-]*\s*:/i.test(d)).length;
        }
      }
      log(`declarations seen: ${declarations}`);
      for (const v of violations) log(`VIOLATION ${v}`);
      expect(violations).toEqual([]);
      // Anti-vacuity: the styles scanned hold declarations at all.
      expect(declarations).toBeGreaterThan(40);
    } catch (e) {
      failed = true;
      throw e;
    }
  });

  it('first-party plugins use the kit: the scan covers every plugin, the migrated ones with non-empty kit fragments', () => {
    const dirs = readdirSync(PLUGINS).filter(d => existsSync(join(PLUGINS, d, 'ah-plugin.json')));
    expect(scanned.map(s => s.plugin).sort()).toEqual(dirs.sort());
    for (const s of scanned) expect(s.fragments.length, s.plugin).toBeGreaterThan(0);
    // Vacuity guard: at least the two migrated plugins, each with non-empty
    // fragments whose root opts in to the kit.
    expect(MIGRATED.length).toBeGreaterThanOrEqual(2);
    for (const plugin of MIGRATED) {
      const s = scanned.find(x => x.plugin === plugin);
      expect(s, plugin).toBeDefined();
      expect(s!.fragments.length, plugin).toBeGreaterThanOrEqual(5);
      for (const f of s!.fragments) {
        expect(f.html.length, `${plugin} ${f.name}`).toBeGreaterThan(200);
        const root = new JSDOM(f.html).window.document.body.firstElementChild!;
        expect(root.classList.contains('ah-kit'), `${plugin} ${f.name} root`).toBe(true);
        expect(root.classList.contains('ah-panel'), `${plugin} ${f.name} root`).toBe(true);
      }
    }
  });

  it('first-party plugins use the kit: negative control, the scan sees every kind of violation', () => {
    const bad = [
      '<section class="ah-kit"><style>.x{color:var(--surface-card)}</style></section>',
      '<section class="ah-kit"><style>.x{background:#0b0f14}</style></section>',
      '<section class="ah-kit"><style>.x{border:1px solid rgb(1, 2, 3)}</style></section>',
      '<section class="ah-kit"><style>.x{outline:2px solid tomato}</style></section>',
      '<section class="ah-kit"><style>.x{font-size:var(--text-xs)}</style></section>',
      '<section class="ah-kit"><span style="color: red"></span></section>',
      '<section class="ah-kit"><span style="flex-grow:1;background:var(--status-error)"></span></section>',
      '<section class="ah-kit"><svg><rect fill="#fff"></rect></svg></section>',
    ];
    for (const html of bad) expect(fragmentViolations(html), html).toHaveLength(1);
    // What a kit fragment may write passes.
    expect(
      fragmentViolations(
        '<section class="ah-kit"><style>.x{color:var(--ah-text);background:color-mix(in oklab, var(--ah-tone-error) 9%, transparent);' +
          'border:1px solid currentColor;white-space:nowrap;content:"red"}</style>' +
          '<span style="flex-grow:3"></span><svg><rect fill="currentColor" stroke="var(--ah-brand)"></rect></svg></section>',
      ),
    ).toEqual([]);
  });
});
