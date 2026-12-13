/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * FST-B-30: the human message in effect sticks to the top of the feed
 * feed's scroll area. The latest human row (`[data-row-kind=user]`, self or
 * another operator) whose top has reached the top of the visible feed
 * (within the scroller's `scroll-padding-top`, the 32 px band + its 12 px
 * opaque mask) is
 * shown collapsed: the bubble's geometry (its left and right edges, the
 * avatar on the right in the avatar column), tint and edge, the name, one
 * ellipsized line, its time; 32 px in all, a soft fade below it. While any
 * part of the message itself is still visible below the band no copy is
 * shown; the next human message reaching the top replaces it (sticky
 * section headers). A click or Enter scrolls to the message (smooth unless
 * motion is off) and opens it.
 *
 * It is an overlay: a zero-height `position: sticky` anchor at the top of
 * the scroller, so nothing reflows. The page's outstanding feedback rows
 * (QuestionStrip, TDP-AREQ22) sit above the scroller, so the bar is always
 * directly under them. Positions are read in one rAF per scroll / resize
 * (reads only, then one signal write): no layout thrash.
 *
 * DOM: `[data-sticky-user][data-row-id=<source row>]` on the bar.
 */

import { For, Show, createMemo, createSignal, onCleanup, onMount } from 'solid-js';

import { format, t } from '../../l10n';
import { PersonMark, authorColor } from './marks.js';
import { motionDuration, motionEnabled, scrollBehavior } from '../../lib/motion.js';
import type { FeedItem } from '../../lib/activity-feed/feed-items.js';
import type { Expansion } from './expansion.js';

/** The bar's band at the top of the scroller, px (≤ 32, FST-B-30). */
export const STICKY_ZONE = 32;
/** The opaque strip under the band before its fade, px (sticky-message.css). */
const MASK_OPAQUE = 12;
/**
 * The scroller's `scroll-padding-top`: a jump puts a row's top just under
 * the band's opaque mask. A human row whose top is within it counts as at
 * the top.
 */
const SCROLL_PAD = STICKY_ZONE + MASK_OPAQUE;
/** The cross-fade (≤ 120 ms, FST-B-30). */
const FADE_MS = 120;

export interface StickyMessageProps {
  /** The feed's scroll container (it gets `scroll-padding-top`). */
  scroller: () => HTMLElement | undefined;
  /** The feed's items (searched by row id, children included). */
  items: readonly FeedItem[];
  expansion: () => Expansion;
  /** Called before the jump (the harness leaves follow mode). */
  onJump?: () => void;
}

/** The bar's accessible name: whose message, its time when known, its line. */
function barLabel(self: boolean, author: string, time: string, line: string): string {
  if (self) {
    return time
      ? format(
          t({
            comment: 'time: when it was sent (HH:MM:SS); line: the message, on one line',
          })`Your message in effect (${time}): ${line}. Go to the message.`,
        )
      : format(
          t({
            comment: 'line: the message, on one line',
          })`Your message in effect: ${line}. Go to the message.`,
        );
  }
  return time
    ? format(
        t({
          comment:
            'author: the person who sent it; time: when it was sent (HH:MM:SS); line: the message, on one line',
        })`${author}'s message in effect (${time}): ${line}. Go to the message.`,
      )
    : format(
        t({
          comment: 'author: the person who sent it; line: the message, on one line',
        })`${author}'s message in effect: ${line}. Go to the message.`,
      );
}

/** One line of a message: markdown markers and whitespace runs dropped. */
function oneLine(text: string): string {
  return text
    .replace(/```[\s\S]*?```/g, ' ')
    .replace(/^\s{0,3}(?:#{1,6}|>|[-*+]|\d+\.)\s+/gm, '')
    .replace(/[*_`]+/g, '')
    .replace(/\s+/g, ' ')
    .trim();
}

export function StickyMessage(props: StickyMessageProps) {
  const byId = createMemo(() => {
    const map = new Map<string, FeedItem>();
    const walk = (list: readonly FeedItem[]) => {
      for (const item of list) {
        if (item.kind === 'user') map.set(item.id, item);
        walk(item.children);
      }
    };
    walk(props.items);
    return map;
  });
  const [current, setCurrent] = createSignal<string | undefined>();
  const [leaving, setLeaving] = createSignal<string | undefined>();
  let leaveTimer: ReturnType<typeof setTimeout> | undefined;

  const show = (id: string | undefined) => {
    const was = current();
    if (id === was) return;
    clearTimeout(leaveTimer);
    if (was && motionEnabled()) {
      // A swap cross-fades: the old copy fades out under the new one.
      setLeaving(was);
      leaveTimer = setTimeout(() => setLeaving(undefined), motionDuration(FADE_MS));
    } else setLeaving(undefined);
    setCurrent(id);
  };

  const measure = () => {
    const scroller = props.scroller();
    if (!scroller) return;
    const top = scroller.getBoundingClientRect().top;
    const zone = top + SCROLL_PAD + 1;
    let found: Element | undefined;
    for (const row of scroller.querySelectorAll('[data-feed-row][data-row-kind="user"]')) {
      if (row.getBoundingClientRect().top > zone) break;
      found = row;
    }
    // The message itself still shows below the zone: no copy.
    if (!found || found.getBoundingClientRect().bottom > top + STICKY_ZONE) return show(undefined);
    const id = (found as HTMLElement).dataset['rowId'];
    show(id && byId().has(id) ? id : undefined);
  };

  let frame = 0;
  const schedule = () => {
    if (frame) return;
    frame = requestAnimationFrame(() => {
      frame = 0;
      measure();
    });
  };

  onMount(() => {
    const scroller = props.scroller();
    if (!scroller) return;
    scroller.style.scrollPaddingTop = `${SCROLL_PAD}px`;
    scroller.addEventListener('scroll', schedule, { passive: true });
    const observer =
      typeof ResizeObserver === 'undefined' ? undefined : new ResizeObserver(schedule);
    observer?.observe(scroller);
    if (scroller.lastElementChild) observer?.observe(scroller.lastElementChild);
    schedule();
    onCleanup(() => {
      scroller.removeEventListener('scroll', schedule);
      observer?.disconnect();
      cancelAnimationFrame(frame);
      clearTimeout(leaveTimer);
      scroller.style.scrollPaddingTop = '';
    });
  });

  const jump = (id: string) => {
    const scroller = props.scroller();
    const row = scroller?.querySelector<HTMLElement>(
      `[data-feed-row][data-row-id="${CSS.escape(id)}"]`,
    );
    if (!row) return;
    props.onJump?.();
    const item = byId().get(id);
    const expansion = props.expansion();
    if (item && item.moreLines > 0 && expansion.level(id) === 0) expansion.setLevel(id, 1);
    // After the open has laid out: the row's top under the zone (scroll-padding-top).
    requestAnimationFrame(() => {
      row.scrollIntoView({ block: 'start', behavior: scrollBehavior() });
      const target =
        row.tabIndex >= 0
          ? row
          : [...row.querySelectorAll<HTMLElement>('[data-af-disclosure]')].find(
              b => b.closest('[data-feed-row]') === row,
            );
      target?.focus({ preventScroll: true });
    });
  };

  /** The copies on screen: the leaving one (fading out) under the current one. */
  const layers = () => {
    const gone = leaving();
    const now = current();
    return [gone !== now ? gone : undefined, now].filter((id): id is string => id !== undefined);
  };

  return (
    <div class="af-sticky-anchor" aria-live="off">
      <For each={layers()}>
        {id => (
          <Show when={byId().get(id)}>
            {item => {
              const gone = () => id !== current();
              const self = () => item().author.role === 'self';
              const line = () => oneLine(item().text);
              return (
                <button
                  type="button"
                  class="af-sticky-bar"
                  data-leaving={gone() ? '' : undefined}
                  data-sticky-user={gone() ? undefined : ''}
                  data-sticky-user-leaving={gone() ? '' : undefined}
                  data-row-id={item().id}
                  data-author={item().author.role}
                  tabindex={gone() ? -1 : 0}
                  aria-hidden={gone() ? 'true' : undefined}
                  aria-label={barLabel(self(), item().author.name, item().timeLabel, line())}
                  title={item().text}
                  style={{ '--af-author': authorColor(item().author) }}
                  onClick={() => jump(item().id)}
                >
                  {/* FST-B-40: no name; the avatar names the author. */}
                  <span class="af-sticky-text" dir="auto">
                    {line()}
                  </span>
                  <Show when={item().timeLabel}>
                    <time
                      class="af-sticky-time"
                      dateTime={new Date(item().startMs).toISOString()}
                      title={item().timeTitle}
                    >
                      {/* HH:MM as the rows' times (FST-B-28); seconds in the tooltip. */}
                      {item().timeLabel.replace(/^(\d+:\d\d):\d\d$/, '$1')}
                    </time>
                  </Show>
                  {/* In the avatar column, at the x of every avatar (FST-B-13). */}
                  <span class="af-sticky-mark af-mark" data-avatar>
                    <PersonMark author={item().author} />
                  </span>
                </button>
              );
            }}
          </Show>
        )}
      </For>
    </div>
  );
}
