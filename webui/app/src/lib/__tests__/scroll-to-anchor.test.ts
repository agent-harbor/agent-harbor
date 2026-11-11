/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Several task details pages are mounted at once (TDP-AREQ1) and two can show
 * the same file, so an anchor id exists twice in the document. The scroll goes
 * to the element of the page that asked for it, not to the first one in the
 * document.
 *
 * Mocks: `scrollIntoView` (jsdom has no layout); the DOM is real.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';

import { findAnchor, scrollToAnchor } from '../scroll-to-anchor';

afterEach(() => {
  document.body.innerHTML = '';
});

function twoPages() {
  document.body.innerHTML = `
    <div id="page-a"><section id="src-auth-oauth2-ts">A</section></div>
    <div id="page-b"><section id="src-auth-oauth2-ts">B</section></div>`;
  return {
    a: document.getElementById('page-a')!,
    b: document.getElementById('page-b')!,
  };
}

describe('scrollToAnchor', () => {
  it('tdp_areq1_finds_the_anchor_inside_the_page_that_asked_not_the_first_in_the_document', () => {
    const { a, b } = twoPages();
    expect(findAnchor(b, 'src-auth-oauth2-ts')?.textContent).toBe('B');
    expect(findAnchor(a, 'src-auth-oauth2-ts')?.textContent).toBe('A');
    // The document-wide lookup is the bug: it answers with the first page's element.
    expect(document.getElementById('src-auth-oauth2-ts')?.textContent).toBe('A');
  });

  it('tdp_areq1_scrolls_the_element_of_the_asking_page', () => {
    const { b } = twoPages();
    const scrolled: string[] = [];
    Element.prototype.scrollIntoView = vi.fn(function (this: Element) {
      scrolled.push(this.textContent ?? '');
    });
    expect(scrollToAnchor(b, 'src-auth-oauth2-ts')).toBe(true);
    expect(scrolled).toEqual(['B']);
  });

  it('tdp_areq1_an_anchor_that_is_not_in_the_page_is_not_found', () => {
    const { a } = twoPages();
    expect(scrollToAnchor(a, 'nowhere')).toBe(false);
  });

  it('tdp_areq1_without_a_root_it_falls_back_to_the_document', () => {
    twoPages();
    expect(findAnchor(undefined, 'src-auth-oauth2-ts')?.textContent).toBe('A');
  });
});
