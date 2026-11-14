/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The structural signature of a rendered page (WTA-AREQ7,
 * specs/WebUI-Testing-Architecture.md § Page Views and ViewModels): the tree of
 * the regions a page is made of, without text, class or style. Two renderings
 * of the same page View over the same services have equal signatures; a route
 * or a story that arranges the page differently does not.
 *
 * A node appears when it names a region: it has a `data-testid`, a `role`, an
 * `aria-label`, or is a landmark element. Everything else is transparent, so
 * wrapper elements a provider adds do not matter. `hidden`/`inert`/`aria-hidden`
 * state is part of the signature, because a view that stays mounted but hidden
 * (TDP-AREQ11) is a different page from one that is absent.
 */

const LANDMARKS = new Set(['header', 'nav', 'main', 'aside', 'footer', 'section', 'form']);

function describe(element: Element): string | null {
  const testId = element.getAttribute('data-testid');
  const role = element.getAttribute('role');
  const label = element.getAttribute('aria-label');
  const landmark = LANDMARKS.has(element.tagName.toLowerCase());
  if (!testId && !role && !label && !landmark) return null;

  const parts = [element.tagName.toLowerCase()];
  if (testId) parts.push(`#${testId}`);
  if (role) parts.push(`[role=${role}]`);
  if (label) parts.push(`[label=${label}]`);
  if (element.hasAttribute('inert')) parts.push('[inert]');
  if (element.getAttribute('aria-hidden') === 'true') parts.push('[aria-hidden]');
  return parts.join('');
}

/** Indented lines, one per region, in document order. */
export function structuralSignature(root: Element): string {
  const lines: string[] = [];
  const visit = (element: Element, depth: number): void => {
    const own = describe(element);
    if (own !== null) lines.push(`${'  '.repeat(depth)}${own}`);
    for (const child of Array.from(element.children)) {
      visit(child, own === null ? depth : depth + 1);
    }
  };
  visit(root, 0);
  return lines.join('\n');
}

/** The first line at which two signatures differ, for a readable failure. */
export function firstDifference(a: string, b: string): string | null {
  if (a === b) return null;
  const left = a.split('\n');
  const right = b.split('\n');
  for (let i = 0; i < Math.max(left.length, right.length); i++) {
    if (left[i] !== right[i]) {
      return `line ${i + 1}: route has ${JSON.stringify(left[i] ?? '(end)')}, story has ${JSON.stringify(right[i] ?? '(end)')}`;
    }
  }
  return null;
}
