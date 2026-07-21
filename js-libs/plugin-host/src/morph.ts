// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * A small morphdom/idiomorph-style **in-place DOM morph**.
 *
 * The AH mini-LiveView runtime morphs each streamed HTML fragment into a
 * contribution's box rather than replacing `innerHTML`, so that live nodes — a
 * focused input, its selection, a scrolled container — survive the update. The
 * key property is **node reuse**: a node matched between the old and new trees is
 * mutated in place, never recreated, so the browser keeps its focus, selection,
 * and scroll offset. Children are matched by `id` (keyed) first, then positionally.
 *
 * This is the DOM half of the frame protocol; it is framework-agnostic (no
 * SolidJS dependency) and runs identically under jsdom (tests) and a real browser.
 */

/** The DOM context this morph needs, injected so it runs under jsdom too. */
export interface MorphEnv {
  /** The currently focused element, or null — its live value is preserved. */
  activeElement: Element | null;
}

const ELEMENT_NODE = 1;
const TEXT_NODE = 3;

/** A form control whose live value must be preserved while it is focused. */
function isEditable(el: Element): el is HTMLInputElement | HTMLTextAreaElement | HTMLSelectElement {
  const t = el.tagName;
  return t === 'INPUT' || t === 'TEXTAREA' || t === 'SELECT';
}

function keyOf(node: Node): string | null {
  if (node.nodeType !== ELEMENT_NODE) return null;
  const id = (node as Element).getAttribute('id');
  return id && id.length > 0 ? id : null;
}

function compatible(a: Node, b: Node): boolean {
  if (a.nodeType !== b.nodeType) return false;
  if (a.nodeType === ELEMENT_NODE) {
    return (a as Element).tagName === (b as Element).tagName;
  }
  return true;
}

/** Sync attributes of `from` to match `to` (add/update/remove). */
function morphAttributes(from: Element, to: Element, env: MorphEnv): void {
  const focused = env.activeElement === from && isEditable(from);

  // Add/update.
  for (const attr of Array.from(to.attributes)) {
    // Never overwrite the live value of the focused field — preserve user input.
    if (focused && (attr.name === 'value' || attr.name === 'checked')) continue;
    if (from.getAttribute(attr.name) !== attr.value) {
      from.setAttribute(attr.name, attr.value);
    }
  }
  // Remove attributes no longer present.
  for (const attr of Array.from(from.attributes)) {
    if (!to.hasAttribute(attr.name)) {
      if (focused && (attr.name === 'value' || attr.name === 'checked')) continue;
      from.removeAttribute(attr.name);
    }
  }

  // Reflect the value attribute onto the live property for non-focused inputs so
  // a server-driven value change is honored; a focused field keeps user input.
  if (isEditable(from) && !focused) {
    const nextValue = to.getAttribute('value');
    if (nextValue !== null && (from as HTMLInputElement).value !== nextValue) {
      (from as HTMLInputElement).value = nextValue;
    }
  }
}

/** Morph `from` in place so it matches `to` (same node type assumed). */
export function morphNode(from: Node, to: Node, env: MorphEnv): void {
  if (from.nodeType === TEXT_NODE) {
    if (from.nodeValue !== to.nodeValue) from.nodeValue = to.nodeValue;
    return;
  }
  if (from.nodeType !== ELEMENT_NODE) return;

  morphAttributes(from as Element, to as Element, env);
  morphChildren(from as Element, to as Element, env);
}

/** Match and morph the children of `from` to match `to` (attributes untouched). */
export function morphChildren(from: Element, to: Element, env: MorphEnv): void {
  // Index keyed children of `from` for O(1) lookup by id.
  const keyed = new Map<string, Element>();
  for (let c = from.firstChild; c; c = c.nextSibling) {
    const k = keyOf(c);
    if (k) keyed.set(k, c as Element);
  }

  let curFrom = from.firstChild;
  let curTo = to.firstChild;

  while (curTo) {
    const nextTo = curTo.nextSibling;
    const toKey = keyOf(curTo);

    let matched: Node | null = null;
    if (toKey && keyed.has(toKey)) {
      matched = keyed.get(toKey)!;
    } else if (curFrom && !keyOf(curFrom) && !toKey && compatible(curFrom, curTo)) {
      matched = curFrom;
    }

    if (matched) {
      // Bring the matched node into the current position, then morph it.
      if (matched !== curFrom) {
        from.insertBefore(matched, curFrom);
      } else {
        curFrom = curFrom.nextSibling;
      }
      morphNode(matched, curTo, env);
    } else {
      // No match: adopt the incoming node (moved out of the throwaway `to` tree).
      from.insertBefore(from.ownerDocument!.importNode(curTo, true), curFrom);
    }

    curTo = nextTo;
  }

  // Remove any leftover `from` children the new tree no longer contains.
  while (curFrom) {
    const next = curFrom.nextSibling;
    from.removeChild(curFrom);
    curFrom = next;
  }
}
