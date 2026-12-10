/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `openingExpansion` (FST-B-55; FST-B-24's round-4 note): the task page's
 * feed leaves follow mode before a row opens further, and only then. A
 * collapse, or a step that wraps from raw back to rest, keeps following.
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import {
  createExpansion,
  openingExpansion,
} from '@agent-harbor/webui-shared/components/activity-feed/expansion';

function wrapped() {
  const beforeOpen = vi.fn();
  const expansion = createRoot(() => openingExpansion(createExpansion(), beforeOpen));
  return { expansion, beforeOpen };
}

describe('openingExpansion', () => {
  it('calls beforeOpen before each opening change, and the change still applies', () => {
    const { expansion, beforeOpen } = wrapped();
    beforeOpen.mockImplementation(() => expect(expansion.level('a')).toBe(0));
    expansion.toggle('a');
    expect(beforeOpen).toHaveBeenCalledTimes(1);
    expect(expansion.level('a')).toBe(1);

    beforeOpen.mockReset();
    expansion.step('a');
    expansion.setLevel('a', 3);
    expansion.toggleFull('b');
    expect(beforeOpen).toHaveBeenCalledTimes(3);
    expect(expansion.level('a')).toBe(3);
    expect(expansion.isFull('b')).toBe(true);
    expansion.expandAll([]);
    expect(beforeOpen).toHaveBeenCalledTimes(4);
  });

  it('calls nothing for a collapse or a step back to rest', () => {
    const { expansion, beforeOpen } = wrapped();
    expansion.setLevel('a', 3);
    expansion.setLevel('b', 1);
    beforeOpen.mockReset();
    expansion.step('a');
    expansion.toggle('b');
    expansion.setLevel('a', 0);
    expansion.collapseAll();
    expect(beforeOpen).not.toHaveBeenCalled();
    expect(expansion.level('a')).toBe(0);
    expect(expansion.level('b')).toBe(0);
  });
});
