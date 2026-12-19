/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Extension Page Kit's layer (specs/Design-System/UI-Kit.md § The Extension
 * Page Kit; plan milestones/2026-12-16-Shared-UI-Kit.milestones.org, UIK-M3),
 * held to the foundation's guards (§ Guards):
 *
 * - the committed build equals a fresh one (`just ui-kit-build`);
 * - it reads kit tokens only, and every token it reads has a bridge row or is
 *   a constant of the foundation;
 * - every rule is confined to `.ah-kit` inside `@layer ah-kit`, so a fragment
 *   without `ah-kit` is never matched;
 * - the WebUI and Storybook load it after the scoped build;
 * - the story fragment uses every class the layer defines and carries the
 *   controls the browser check reads ("extension panel follows a theme
 *   switch", webui/app/scripts/ui-kit-visual-check.ts).
 */

import { readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { JSDOM } from 'jsdom';
import { describe, expect, it } from 'vitest';

import { UI_KIT_TOKENS } from '@agent-harbor/webui-shared/lib/ui-kit-tokens';
import {
  kitTokenViolations,
  parseNodes,
  splitTopLevel,
  stripComments,
  tokensDeclared,
  tokensRead,
} from '../../scripts/ui-kit/build';
import {
  EXTENSION_KIT_SOURCE,
  UI_KIT_BUILT,
  UI_KIT_SOURCE,
  freshBuilds,
} from '../../scripts/build-ui-kit';
import {
  KIT_FRAGMENT_HTML,
  PLAIN_FRAGMENT_HTML,
} from '../stories/design-system/extension-kit-fragment';

const SOURCE = readFileSync(EXTENSION_KIT_SOURCE, 'utf8');
const BUILD = readFileSync(join(UI_KIT_BUILT, 'extension-kit.css'), 'utf8');
const FOUNDATION = readFileSync(UI_KIT_SOURCE, 'utf8');

/** Every selector of a build, at any depth of grouping rules. */
function selectorsOf(css: string): string[] {
  const out: string[] = [];
  const walk = (text: string): void => {
    for (const node of parseNodes(text)) {
      if (node.kind !== 'block') continue;
      if (node.prelude.startsWith('@')) walk(node.body);
      else out.push(...splitTopLevel(node.prelude).map(s => s.trim()));
    }
  };
  walk(stripComments(css));
  return out;
}

/** The classes a stylesheet defines. */
const classesOf = (css: string) =>
  new Set([...stripComments(css).matchAll(/\.(ah-[\w-]+)/g)].map(m => m[1]!));

describe('extension kit layer', () => {
  it('the committed build equals a fresh build (run `just ui-kit-build`)', () => {
    expect(BUILD).toBe(freshBuilds()['extension-kit.css']);
  });

  it('reads kit tokens only: no WebUI token, no colour literal', () => {
    expect(kitTokenViolations(SOURCE)).toEqual([]);
    expect(kitTokenViolations(BUILD)).toEqual([]);
    // Negative control: the checker does see a WebUI token and a literal.
    expect(kitTokenViolations('.x { color: var(--surface-card); background: #fff; }')).toHaveLength(
      2,
    );
  });

  it('every token it reads has a bridge row or is a constant of the foundation', () => {
    const defined = new Set([
      ...Object.keys(UI_KIT_TOKENS),
      '--ah-page',
      ...tokensDeclared(FOUNDATION),
    ]);
    const read = [...tokensRead(SOURCE)];
    expect(read.length).toBeGreaterThanOrEqual(8);
    expect(read.filter(name => !defined.has(name))).toEqual([]);
  });

  it('confines every rule to .ah-kit inside @layer ah-kit', () => {
    const top = parseNodes(stripComments(BUILD));
    expect(top).toHaveLength(1);
    expect(top[0]!.kind === 'block' && top[0]!.prelude).toBe('@layer ah-kit');
    const selectors = selectorsOf(BUILD);
    expect(selectors.length).toBeGreaterThan(12);
    expect(selectors.filter(s => !s.includes(':where(.ah-kit, .ah-kit *)'))).toEqual([]);
    // The narrow layout reads the panel's own width, not the viewport's.
    expect(BUILD).toMatch(/@container ah-panel \(max-width: 40ch\)/);
    expect(BUILD).not.toMatch(/@media/);
  });

  it('matches the kit fragment and nothing of the same markup without ah-kit', () => {
    const dom = new JSDOM(`<body>${KIT_FRAGMENT_HTML}${PLAIN_FRAGMENT_HTML}</body>`);
    const { document } = dom.window;
    let inside = 0;
    const outside: string[] = [];
    for (const selector of selectorsOf(BUILD)) {
      for (const el of document.querySelectorAll(selector)) {
        if (el.closest('.ah-kit')) inside++;
        else outside.push(`${selector} → <${el.tagName.toLowerCase()}>`);
      }
    }
    expect(outside).toEqual([]);
    expect(inside).toBeGreaterThan(10);
  });
});

describe('extension kit loading', () => {
  it('the WebUI loads the scoped build and the layer after app.css', () => {
    const app = readFileSync(resolve(__dirname, '../app.tsx'), 'utf8');
    const appCss = app.indexOf("import './app.css';");
    const scoped = app.indexOf("assets/ui-kit/built/ah-ui-kit.scoped.css';");
    const layer = app.indexOf("assets/ui-kit/built/extension-kit.css';");
    expect(appCss).toBeGreaterThan(0);
    expect(scoped).toBeGreaterThan(appCss);
    expect(layer).toBeGreaterThan(scoped);
  });

  it('Storybook injects both in the one style element the leak check switches', () => {
    const preview = readFileSync(resolve(__dirname, '../../.storybook/preview.tsx'), 'utf8');
    expect(preview).toMatch(/extension-kit\.css\?inline/);
    expect(preview).toMatch(
      /kitStyle\.textContent = `\$\{uiKitScopedCss\}\\n\$\{extensionKitCss\}`/,
    );
  });
});

describe('extension kit story fragment', () => {
  const dom = new JSDOM(`<body>${KIT_FRAGMENT_HTML}${PLAIN_FRAGMENT_HTML}</body>`);
  const { document } = dom.window;
  const kit = document.querySelector('[data-testid="kit-fragment"]')!;
  const plain = document.querySelector('[data-testid="plain-fragment"]')!;

  it('has the ah-kit root and one of each control the theme check reads (vacuity guard)', () => {
    expect(kit.classList.contains('ah-kit')).toBe(true);
    expect(kit.querySelectorAll('th').length).toBeGreaterThanOrEqual(1);
    expect(kit.querySelectorAll('.ah-badge').length).toBeGreaterThanOrEqual(1);
    expect(kit.querySelectorAll('.ah-btn-primary').length).toBeGreaterThanOrEqual(1);
    expect(kit.querySelectorAll('[data-testid="kit-th"], [data-testid="kit-badge"]')).toHaveLength(
      2,
    );
    expect(kit.querySelector('figure[data-ah-chart] figcaption')).not.toBeNull();
  });

  it('the negative control is the same markup without ah-kit', () => {
    expect(plain.classList.contains('ah-kit')).toBe(false);
    expect(plain.closest('.ah-kit')).toBeNull();
    expect(plain.innerHTML).toBe(kit.innerHTML);
  });

  it('uses every class the layer defines', () => {
    const used = new Set([...kit.querySelectorAll('[class]')].flatMap(el => [...el.classList]));
    for (const c of kit.classList) used.add(c);
    const defined = classesOf(SOURCE);
    expect(defined.size).toBeGreaterThanOrEqual(6);
    expect([...defined].filter(name => !used.has(name))).toEqual([]);
  });

  it('carries no style or script of its own', () => {
    expect(KIT_FRAGMENT_HTML).not.toMatch(/<style|<script|\son\w+=/i);
    // Inline style only for the stacked bar's proportions (spec § Classes).
    const styled = [...kit.querySelectorAll('[style]')];
    expect(styled.every(el => /^flex-grow: \d+$/.test(el.getAttribute('style')!))).toBe(true);
  });
});
