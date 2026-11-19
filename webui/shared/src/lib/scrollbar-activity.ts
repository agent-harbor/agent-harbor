/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Keeps a quiet scrollbar (`.scrollbars-autohide`, shown while the pointer is
 * over its area) shown while it is being dragged. A drag leaves the area as
 * soon as the pointer moves off it, and macOS overlay scrollbars take no room
 * in the box, so a press on them is not "right of the content". What marks a
 * drag: a press in a classic scrollbar's gutter, or the element scrolling
 * while a pointer is pressed and no wheel or key moved it. The scrolled
 * element gets `data-scrollbar-active` until the press ends and the scrolling
 * settles; the stylesheet shows its rail while it has it.
 */

/** How long a released rail stays shown after its last scroll, ms. */
const IDLE_MS = 800;
/** A scroll this soon after a wheel or a key is theirs, not a drag, ms. */
const INTENT_MS = 250;

export const SCROLLBAR_ACTIVE_ATTR = 'data-scrollbar-active';

/** Starts tracking inside `root`; returns the stop. */
export function trackScrollbarActivity(
  root: HTMLElement,
  options: { idleMs?: number; now?: () => number } = {},
): () => void {
  const idleMs = options.idleMs ?? IDLE_MS;
  const now = options.now ?? (() => Date.now());
  let pressed = false;
  let lastIntent = -Infinity;
  const active = new Map<HTMLElement, ReturnType<typeof setTimeout> | null>();

  const mark = (el: HTMLElement) => {
    const timer = active.get(el);
    if (timer) clearTimeout(timer);
    active.set(el, null);
    el.setAttribute(SCROLLBAR_ACTIVE_ATTR, '');
  };
  const settle = (el: HTMLElement) => {
    const timer = active.get(el);
    if (timer) clearTimeout(timer);
    active.set(
      el,
      setTimeout(() => {
        active.delete(el);
        el.removeAttribute(SCROLLBAR_ACTIVE_ATTR);
      }, idleMs),
    );
  };

  const onIntent = () => {
    lastIntent = now();
  };
  const onPointerDown = (event: PointerEvent) => {
    pressed = true;
    const el = event.target instanceof HTMLElement ? event.target : null;
    if (!el) return;
    // A classic scrollbar's gutter: right of (or below) the content box.
    const rect = el.getBoundingClientRect();
    const x = event.clientX - rect.left;
    const y = event.clientY - rect.top;
    const scrollsY = el.scrollHeight > el.clientHeight;
    const scrollsX = el.scrollWidth > el.clientWidth;
    if (
      (scrollsY && el.clientWidth > 0 && x > el.clientWidth) ||
      (scrollsX && y > el.clientHeight)
    ) {
      mark(el);
    }
  };
  const onPointerUp = () => {
    pressed = false;
    for (const el of active.keys()) {
      if (active.get(el) === null) settle(el);
    }
  };
  const onScroll = (event: Event) => {
    const el = event.target instanceof HTMLElement ? event.target : null;
    if (!el || !root.contains(el)) return;
    if (pressed && now() - lastIntent > INTENT_MS) mark(el);
    else if (active.has(el) && active.get(el) !== null) settle(el);
  };

  root.addEventListener('wheel', onIntent, { capture: true, passive: true });
  root.addEventListener('keydown', onIntent, { capture: true });
  root.addEventListener('pointerdown', onPointerDown, { capture: true });
  // `scroll` does not bubble: listen in the capture phase for every scroller inside.
  root.addEventListener('scroll', onScroll, { capture: true, passive: true });
  window.addEventListener('pointerup', onPointerUp);
  window.addEventListener('pointercancel', onPointerUp);
  return () => {
    root.removeEventListener('wheel', onIntent, { capture: true });
    root.removeEventListener('keydown', onIntent, { capture: true });
    root.removeEventListener('pointerdown', onPointerDown, { capture: true });
    root.removeEventListener('scroll', onScroll, { capture: true });
    window.removeEventListener('pointerup', onPointerUp);
    window.removeEventListener('pointercancel', onPointerUp);
    for (const [el, timer] of active) {
      if (timer) clearTimeout(timer);
      el.removeAttribute(SCROLLBAR_ACTIVE_ATTR);
    }
    active.clear();
  };
}
