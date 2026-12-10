/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/** Smooth-scrolls to the element with this id; `false` when the page has none. */
export function scrollToElement(elementId: string): boolean {
  const element = document.getElementById(elementId);
  if (element) {
    element.scrollIntoView({ behavior: 'smooth' });
    return true;
  }
  return false;
}

/**
 * Smooth-scrolls to a section of the current page, or, on a page that does not
 * have it (the shared navbar renders on every page), goes to that section of
 * the home page.
 */
export function scrollToElementOrNavigate(elementId: string, page = '/'): void {
  if (!scrollToElement(elementId)) {
    window.location.assign(`${page}#${elementId}`);
  }
}
