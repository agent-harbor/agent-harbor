/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Scrolls to an anchor inside one page. Several task details pages are mounted
 * at once (the one on screen and the warm ones, specs/WebUI-Task-Details-Page.md
 * TDP-AREQ1), and two of them can show the same file, so the same element id
 * exists more than once in the document; `document.getElementById` returns the
 * first in document order, which may belong to a page that is hidden. The
 * lookup is therefore scoped to the page's own root.
 */

import { scrollBehavior } from '@agent-harbor/webui-shared/lib/motion';

/** The element with `id` inside `root`, or in the document when there is no root. */
export function findAnchor(root: ParentNode | undefined, id: string): HTMLElement | null {
  if (!root) return document.getElementById(id);
  // An attribute selector, not `#id`, so an id that looks like a selector (digits first,
  // dots) needs no escaping beyond its quotes and backslashes.
  const quoted = id.replace(/[\\"]/g, '\\$&');
  return root.querySelector<HTMLElement>(`[id="${quoted}"]`);
}

/** Scroll the anchor `id` of the page rooted at `root` into view. Returns whether it was found. */
export function scrollToAnchor(root: ParentNode | undefined, id: string): boolean {
  const element = findAnchor(root, id);
  if (!element) return false;
  element.scrollIntoView({ behavior: scrollBehavior(), block: 'start' });
  return true;
}
