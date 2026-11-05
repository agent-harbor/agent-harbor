/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The structural signature (WTA-AREQ7): equal for equal regions whatever the
 * text, class, style or wrapper elements, and different when a region is
 * removed, renamed or hidden. The negative controls are what make the parity
 * test of a page meaningful. No mocks: real DOM from jsdom.
 */

import { describe, expect, it } from 'vitest';

import { firstDifference, structuralSignature } from '../structural-signature';

function dom(html: string): Element {
  const host = document.createElement('div');
  host.innerHTML = html;
  return host;
}

const PAGE = `
  <div class="x">
    <header data-testid="task-details-header"><button aria-label="Menu">≡</button></header>
    <section class="wrap"><aside data-testid="task-details-task-list-panel"></aside></section>
    <main><div data-testid="center-view-terminal"></div></main>
  </div>`;

describe('structural signature', () => {
  it('wta_areq7_signature_ignores_text_class_style_and_wrappers', () => {
    const same = `
      <div style="color:red">
        <div><header data-testid="task-details-header" class="a b"><button aria-label="Menu">Different text</button></header></div>
        <section><aside data-testid="task-details-task-list-panel"></aside></section>
        <main><div data-testid="center-view-terminal"></div></main>
      </div>`;
    expect(structuralSignature(dom(same))).toBe(structuralSignature(dom(PAGE)));
  });

  it('wta_areq7_signature_differs_when_a_region_is_mutated', () => {
    const base = structuralSignature(dom(PAGE));
    const removed = PAGE.replace('<aside data-testid="task-details-task-list-panel"></aside>', '');
    const renamed = PAGE.replace('aria-label="Menu"', 'aria-label="Navigation"');
    const hidden = PAGE.replace('<main>', '<main aria-hidden="true">');
    const inert = PAGE.replace(
      '<div data-testid="center-view-terminal">',
      '<div data-testid="center-view-terminal" inert>',
    );
    for (const changed of [removed, renamed, hidden, inert]) {
      expect(structuralSignature(dom(changed))).not.toBe(base);
    }
  });

  it('wta_areq7_first_difference_names_the_line', () => {
    const a = structuralSignature(dom(PAGE));
    const b = structuralSignature(
      dom(PAGE.replace('aria-label="Menu"', 'aria-label="Navigation"')),
    );
    expect(firstDifference(a, a)).toBeNull();
    expect(firstDifference(a, b)).toContain('line');
    expect(firstDifference(a, b)).toContain('Menu');
  });
});
