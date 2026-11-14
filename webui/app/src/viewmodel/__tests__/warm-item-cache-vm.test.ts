/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ1 (specs/WebUI-Task-Details-Page.md): the warm item cache decides
 * which item pages stay mounted. It never decides order: the next and previous
 * ids are the inbox selector's answers, passed in as accessors.
 *
 * Mocks: none. The cache is a pure reactive function of three accessors.
 */

import { createRoot, createSignal } from 'solid-js';
import { describe, expect, it } from 'vitest';

import { createWarmItemCache } from '../warm-item-cache-vm';

function setup(initial: { shown?: string; next?: string | null; prev?: string | null }) {
  const [opening, setOpening] = createSignal<string | null>(null);
  const [shown, setShown] = createSignal<string | undefined>(initial.shown);
  const [next, setNext] = createSignal<string | null>(initial.next ?? null);
  const [prev, setPrev] = createSignal<string | null>(initial.prev ?? null);
  const cache = createWarmItemCache({ shown, next, prev, opening });
  return { cache, setShown, setNext, setPrev, setOpening };
}

describe('createWarmItemCache', () => {
  it('tdp_areq1_holds_the_shown_next_and_previous_items_and_no_more', () => {
    createRoot(dispose => {
      const { cache } = setup({ shown: 'b', next: 'c', prev: 'a' });
      expect([...cache.entries()].sort()).toEqual(['a', 'b', 'c']);
      expect(cache.isShown('b')).toBe(true);
      expect(cache.isShown('c')).toBe(false);
      dispose();
    });
  });

  it('tdp_areq1_holds_only_the_shown_item_when_the_inbox_has_no_neighbours', () => {
    createRoot(dispose => {
      const { cache } = setup({ shown: 'b' });
      expect(cache.entries()).toEqual(['b']);
      dispose();
    });
  });

  it('tdp_areq1_showing_the_next_item_keeps_its_entry_and_only_changes_which_is_shown', () => {
    createRoot(dispose => {
      const { cache, setShown, setNext, setPrev, setOpening } = setup({ shown: 'b', next: 'c' });
      const before = cache.entries();
      // Next pressed: the inbox first says it is opening c and moves its own
      // answers on (b is now Prev, d is next); only then does the route reach c.
      setOpening('c');
      setPrev('b');
      setNext('d');
      setShown('c');
      setOpening(null);
      const after = cache.entries();
      // 'b' and 'c' kept their entries (same order, not rebuilt); only 'd' is new.
      expect(after.slice(0, before.length)).toEqual(before);
      expect(after).toEqual(['b', 'c', 'd']);
      expect(cache.isShown('c')).toBe(true);
      expect(cache.isShown('b')).toBe(false);
      dispose();
    });
  });

  it('tdp_areq1_evicts_the_entry_that_is_no_longer_next_when_the_selector_re_ranks', () => {
    createRoot(dispose => {
      const { cache, setNext } = setup({ shown: 'b', next: 'c' });
      expect(cache.entries()).toContain('c');
      setNext('x');
      expect(cache.entries()).not.toContain('c');
      expect(cache.entries()).toContain('x');
      dispose();
    });
  });

  it('tdp_areq1_a_navigation_outside_the_inbox_evicts_the_page_that_was_left', () => {
    createRoot(dispose => {
      const { cache, setShown } = setup({ shown: 'b', next: 'c' });
      setShown('z');
      expect([...cache.entries()].sort()).toEqual(['c', 'z']);
      dispose();
    });
  });

  it('tdp_areq1_the_shown_item_is_never_listed_twice', () => {
    createRoot(dispose => {
      const { cache } = setup({ shown: 'b', next: 'b', prev: 'b' });
      expect(cache.entries()).toEqual(['b']);
      dispose();
    });
  });
});
