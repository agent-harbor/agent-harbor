/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Follow-the-bottom for a scrolling feed (the operator, 2026-11-19: "scrolling
 * up in the central column keeps snapping back to the bottom"). The feed
 * follows new content only while it is stuck to the bottom:
 *
 * - any scroll up by the user turns following off at once: the wheel, a
 *   touch drag, the keys that scroll up (ArrowUp, PageUp, Home, Shift+Space)
 *   and dragging the scrollbar;
 * - scrolling back to the very bottom (within `bottomSlackPx`) turns it on;
 * - the feed's own scrolls (`scrollToBottom`) and content growth never turn it
 *   off: only the user's intent does, so no window of "ignore the scroll
 *   events" can swallow the user's scroll (the cause of the snapping back).
 *
 * The one implementation for every feed (the task page's activity timeline,
 * the home page's conversation). Framework-free state with a Solid accessor.
 */

import { createSignal, type Accessor } from 'solid-js';

export interface StickToBottomOptions {
  /** How close to the bottom counts as at the bottom, in px (default 4). */
  bottomSlackPx?: number;
  /** Called whenever following turns on or off. */
  onChange?: (following: boolean) => void;
}

export interface StickToBottom {
  /** Whether the feed follows new content. */
  following: Accessor<boolean>;
  /** Attaches to the scrolling element; returns the detach. */
  attach: (element: HTMLElement) => () => void;
  /** Scrolls to the bottom (the feed's own scroll; it never turns following off). */
  scrollToBottom: (behavior?: ScrollBehavior) => void;
  /** New content arrived: scrolls to the bottom when following. */
  contentChanged: (behavior?: ScrollBehavior) => void;
  /** Follows again (a "Jump to latest"), and scrolls to the bottom. */
  resume: (behavior?: ScrollBehavior) => void;
}

const UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home']);

export function createStickToBottom(options: StickToBottomOptions = {}): StickToBottom {
  const slack = options.bottomSlackPx ?? 4;
  const [following, setFollowingSignal] = createSignal(true);
  let element: HTMLElement | null = null;
  let draggingScrollbar = false;
  let lastScrollTop = 0;
  let touchY: number | null = null;

  const setFollowing = (value: boolean) => {
    if (following() === value) return;
    setFollowingSignal(value);
    options.onChange?.(value);
  };
  const atBottom = (el: HTMLElement) => el.scrollHeight - el.scrollTop - el.clientHeight <= slack;
  const scrollToBottom = (behavior: ScrollBehavior = 'auto') => {
    const el = element;
    if (!el) return;
    if (typeof el.scrollTo === 'function') el.scrollTo({ top: el.scrollHeight, behavior });
    else el.scrollTop = el.scrollHeight;
  };

  const attach = (el: HTMLElement) => {
    element = el;
    lastScrollTop = el.scrollTop;
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) setFollowing(false);
    };
    const onTouchStart = (event: TouchEvent) => {
      touchY = event.touches[0]?.clientY ?? null;
    };
    const onTouchMove = (event: TouchEvent) => {
      const y = event.touches[0]?.clientY;
      // A finger moving down scrolls the content up.
      if (touchY !== null && y !== undefined && y > touchY + 2) setFollowing(false);
      if (y !== undefined) touchY = y;
    };
    const onKeyDown = (event: KeyboardEvent) => {
      if (UP_KEYS.has(event.key) || (event.key === ' ' && event.shiftKey)) setFollowing(false);
    };
    const onPointerDown = (event: PointerEvent) => {
      // A press on the scrollbar: right of the content box (or below it).
      const rect = el.getBoundingClientRect();
      const x = event.clientX - rect.left;
      if (el.clientWidth > 0 && x > el.clientWidth) draggingScrollbar = true;
    };
    const onPointerUp = () => {
      draggingScrollbar = false;
    };
    const onScroll = () => {
      const top = el.scrollTop;
      if (atBottom(el)) setFollowing(true);
      else if (draggingScrollbar && top < lastScrollTop) setFollowing(false);
      lastScrollTop = top;
    };
    el.addEventListener('wheel', onWheel, { passive: true });
    el.addEventListener('touchstart', onTouchStart, { passive: true });
    el.addEventListener('touchmove', onTouchMove, { passive: true });
    el.addEventListener('keydown', onKeyDown);
    el.addEventListener('pointerdown', onPointerDown);
    el.addEventListener('scroll', onScroll, { passive: true });
    window.addEventListener('pointerup', onPointerUp);
    return () => {
      el.removeEventListener('wheel', onWheel);
      el.removeEventListener('touchstart', onTouchStart);
      el.removeEventListener('touchmove', onTouchMove);
      el.removeEventListener('keydown', onKeyDown);
      el.removeEventListener('pointerdown', onPointerDown);
      el.removeEventListener('scroll', onScroll);
      window.removeEventListener('pointerup', onPointerUp);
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
  };
}
