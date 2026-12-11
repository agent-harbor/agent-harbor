/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Follow-the-bottom for a scrolling feed (the operator, 2026-11-19: "scrolling
 * up in the central column keeps snapping back to the bottom", and later "it
 * races with the scroll up events and prevents my scrolling"). The feed
 * follows new content only while it is stuck to the bottom:
 *
 * - any scroll up by the user turns following off at once: the wheel, a
 *   touch drag, the keys that scroll up (ArrowUp, PageUp, Home, Shift+Space,
 *   and the feed's own, `k` on the task page; never a key typed into a field,
 *   and with the focus on the page, the keys count by the scroll they cause)
 *   and dragging the scrollbar. It also stops a smooth scroll of the feed's
 *   own that is still under way (the scroll position is pinned where it is);
 * - following turns on again only when a scroll by the user that goes down
 *   (the wheel, the keys that scroll down, a touch drag, the scrollbar)
 *   reaches the very bottom (within `bottomSlackPx`, 1 px by default, which
 *   the first step of a smooth scroll up cannot meet), or on `resume`;
 * - the feed's own scrolls (`scrollToBottom`), content growth and layout
 *   never change the state: a scroll event counts only when the user's input
 *   caused it;
 * - when the feed itself gets shorter or taller (the composer under it grows
 *   upwards or shrinks back, ds-composer-grow), the line at its bottom edge
 *   stays there: the newest line while following.
 *
 * The one implementation for every feed (the task page's activity timeline,
 * the home page's conversation). Framework-free state with a Solid accessor.
 */

import { createSignal, type Accessor } from 'solid-js';

export interface StickToBottomOptions {
  /** How close to the bottom counts as at the bottom, in px (default 1). */
  bottomSlackPx?: number;
  /** Called whenever following turns on or off. */
  onChange?: (following: boolean) => void;
  /** The clock, in ms (tests). */
  now?: () => number;
  /**
   * The feed's own keys that move it up or down, besides the browser's
   * scrolling keys (the task page's feed: `k` and `j` move the focus between
   * cards, which scrolls).
   */
  keys?: { up?: readonly string[]; down?: readonly string[] };
}

export interface StickToBottom {
  /** Whether the feed follows new content. */
  following: Accessor<boolean>;
  /** Attaches to the scrolling element; returns the detach. */
  attach: (element: HTMLElement) => () => void;
  /** Scrolls to the bottom (the feed's own scroll; it never changes following). */
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  /** New content arrived: scrolls to the bottom when following. */
  contentChanged: (behavior?: ScrollBehavior) => void;
  /** Follows again (a "Jump to latest"), and scrolls to the bottom. */
  resume: (behavior?: ScrollBehavior) => void;
  /** Stops following without a scroll of the user's: a seek to a moment (TDP-AREQ7). */
  pause: () => void;
}

const UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home']);
const DOWN_KEYS = new Set(['ArrowDown', 'PageDown', 'End']);

/** A key typed into a field (an answer's textarea in the feed) scrolls nothing. */
function isEditable(target: EventTarget | null): boolean {
  if (!(target instanceof HTMLElement)) return false;
  return (
    target.isContentEditable ||
    target instanceof HTMLInputElement ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement
  );
}
/**
 * How long after the user's input its scroll events still count as the
 * user's: a smooth wheel or key scroll animates for a few hundred ms.
 */
const INTENT_MS = 800;
/** A smooth scroll of the feed's own ends within this, at the latest. */
const OWN_SCROLL_MS = 1500;

type Direction = 'up' | 'down';

export function createStickToBottom(options: StickToBottomOptions = {}): StickToBottom {
  const slack = options.bottomSlackPx ?? 1;
  const now = options.now ?? (() => Date.now());
  const upKeys = new Set([...UP_KEYS, ...(options.keys?.up ?? [])]);
  const downKeys = new Set([...DOWN_KEYS, ...(options.keys?.down ?? [])]);
  const keyDirection = (event: KeyboardEvent): Direction | null => {
    if (event.altKey || event.metaKey) return null;
    if (event.ctrlKey && event.key !== 'Home' && event.key !== 'End') return null;
    if (upKeys.has(event.key) || (event.key === ' ' && event.shiftKey)) return 'up';
    if (downKeys.has(event.key) || event.key === ' ') return 'down';
    return null;
  };
  const [following, setFollowingSignal] = createSignal(true);
  let element: HTMLElement | null = null;
  let lastScrollTop = 0;
  let touchY: number | null = null;
  // The user's last scrolling input: its direction and time.
  let intent: { direction: Direction; at: number } | null = null;
  // A pointer held on the element (a scrollbar drag, overlay scrollbars too).
  let pointerHeld = false;
  // The feed's own scroll under way, and when it started.
  let ownScrollSince: number | null = null;

  const setFollowing = (value: boolean) => {
    if (following() === value) return;
    setFollowingSignal(value);
    options.onChange?.(value);
  };
  const atBottom = (el: HTMLElement) => el.scrollHeight - el.scrollTop - el.clientHeight <= slack;
  const ownScrollActive = () => ownScrollSince !== null && now() - ownScrollSince < OWN_SCROLL_MS;

  const scrollToBottom = (behavior: ScrollBehavior = 'auto') => {
    const el = element;
    if (!el) return;
    ownScrollSince = now();
    if (typeof el.scrollTo === 'function') el.scrollTo({ top: el.scrollHeight, behavior });
    else el.scrollTop = el.scrollHeight;
  };

  /** The user's input: the user's scroll from now on, not the feed's own. */
  const userInput = (direction: Direction) => {
    intent = { direction, at: now() };
    const el = element;
    if (direction === 'up') {
      setFollowing(false);
      // Stop a smooth scroll of the feed's own: pin the position where it is.
      if (el && ownScrollActive()) {
        const top = el.scrollTop;
        if (typeof el.scrollTo === 'function')
          el.scrollTo({ top, behavior: 'instant' as ScrollBehavior });
        else el.scrollTop = top;
        lastScrollTop = el.scrollTop;
      }
    } else if (el && atBottom(el)) {
      // Already at the bottom: nothing scrolls, the input alone resumes.
      setFollowing(true);
    }
    ownScrollSince = null;
  };

  const attach = (el: HTMLElement) => {
    element = el;
    lastScrollTop = el.scrollTop;
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) userInput('up');
      else if (event.deltaY > 0) userInput('down');
    };
    const onTouchStart = (event: TouchEvent) => {
      touchY = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      // A finger moving down scrolls the content up, and moving up scrolls down.
      if (touchY !== null && y !== undefined) {
        if (y > touchY + 2) userInput('up');
        else if (y < touchY - 2) userInput('down');
      }
      if (y !== undefined) touchY = y;
    };
    const onTouchEnd = () => {
      touchY = null;
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (isEditable(event.target)) return;
      const direction = keyDirection(event);
      if (direction) userInput(direction);
    };
    // With the focus on the page itself (a click on the feed's text does not
    // focus it), the browser scrolls the feed under the last click with the
    // keys: they count as the user's from the scroll events they cause, since
    // the keys alone do not say which scroller moves.
    const onDocumentKeyDown = (event: KeyboardEvent) => {
      const doc = el.ownerDocument;
      const target = event.target;
      if (target !== doc.body && target !== doc.documentElement && target !== doc) return;
      const direction = keyDirection(event);
      if (direction) intent = { direction, at: now() };
    };
    const onPointerDown = () => {
      // A press on the element: a scrollbar drag (classic or overlay
      // scrollbars), or a selection that scrolls. Its direction comes from
      // the scroll events it causes.
      pointerHeld = true;
      ownScrollSince = null;
    };
    const onPointerUp = () => {
      pointerHeld = false;
    };
    const onScroll = () => {
      const top = el.scrollTop;
      const delta = top - lastScrollTop;
      lastScrollTop = top;
      if (pointerHeld) {
        // Dragging: the direction is the scroll's own.
        if (delta < 0) setFollowing(false);
        else if (delta > 0 && atBottom(el)) setFollowing(true);
        return;
      }
      const recent = intent !== null && now() - intent.at < INTENT_MS;
      // The feed's own scroll, growth or layout: never changes the state.
      if (!recent || ownScrollActive()) {
        if (ownScrollSince !== null && atBottom(el)) ownScrollSince = null;
        return;
      }
      if (intent?.direction === 'up') {
        if (delta < 0) setFollowing(false);
        return;
      }
      if (delta >= 0 && atBottom(el)) setFollowing(true);
    };
    const onScrollEnd = () => {
      ownScrollSince = null;
    };
    // The feed's own height changes (a composer under it grows upwards,
    // ds-composer-grow): its bottom line stays at its bottom edge. Following,
    // that is the newest line; otherwise the line the user was reading there.
    let viewport = el.clientHeight;
    const resized =
      typeof ResizeObserver === 'undefined'
        ? null
        : new ResizeObserver(() => {
            const next = el.clientHeight;
            // Hidden (no height), or first laid out: nothing to keep.
            if (next === 0) return;
            const shrunk = viewport === 0 ? 0 : viewport - next;
            viewport = next;
            if (shrunk === 0) return;
            if (following()) scrollToBottom();
            else el.scrollTop += shrunk;
          });
    resized?.observe(el);
    el.addEventListener('wheel', onWheel, { passive: true });
    el.addEventListener('touchstart', onTouchStart, { passive: true });
    el.addEventListener('touchmove', onTouchMove, { passive: true });
    el.addEventListener('touchend', onTouchEnd, { passive: true });
    el.addEventListener('keydown', onKeyDown);
    el.ownerDocument.addEventListener('keydown', onDocumentKeyDown);
    el.addEventListener('pointerdown', onPointerDown);
    el.addEventListener('scroll', onScroll, { passive: true });
    el.addEventListener('scrollend', onScrollEnd, { passive: true });
    window.addEventListener('pointerup', onPointerUp);
    window.addEventListener('pointercancel', onPointerUp);
    return () => {
      resized?.disconnect();
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('touchstart', onTouchStart);
      el.removeEventListener('touchmove', onTouchMove);
      el.removeEventListener('touchend', onTouchEnd);
      el.removeEventListener('keydown', onKeyDown);
      el.ownerDocument.removeEventListener('keydown', onDocumentKeyDown);
      el.removeEventListener('pointerdown', onPointerDown);
      el.removeEventListener('scroll', onScroll);
      el.removeEventListener('scrollend', onScrollEnd);
      window.removeEventListener('pointerup', onPointerUp);
      window.removeEventListener('pointercancel', onPointerUp);
      if (element === el) element = null;
    };
  };

  return {
    following,
    attach,
    scrollToBottom,
    contentChanged: behavior => {
      if (following()) scrollToBottom(behavior);
    },
    resume: behavior => {
      setFollowing(true);
      scrollToBottom(behavior);
    },
    pause: () => setFollowing(false),
  };
}
