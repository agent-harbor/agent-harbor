/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7 (specs/WebUI-Task-Details-Page.md): the session timeline as a
 * discreet activity strip, the top edge of the task header (flush with the
 * top of the viewport). One thin (2 px)
 * track over the session's span: active time in a brand tint, idle time a
 * muted hatch, both on an interactive-border base so the track keeps a 3:1
 * edge at rest in both themes. Events are small dots on the track, tinted by
 * kind. At rest the strip stays in the background ("the timeline can be more
 * subtle, both the line itself and the events", operator, 2026-11-18) but is
 * never a hairline; the line thickens and the dots take their full colour
 * while the pointer is over the strip or it has the keyboard focus.
 *
 * The interactions come from the earlier session timeline scrubber: a dot
 * grows under the pointer or the keyboard and a tooltip anchored at it gives
 * its label, its time and, for a moment with a snapshot, that it is a branch
 * point; a click (or Enter / Space on a dot) jumps to what the event is about
 * (its first link: a recorded moment seeks); a right click on a branch point
 * offers Fork here. While the operator views a past moment, a bright
 * marker with a knob shows where; a running session ends in a soft pulse.
 * Hovering anywhere on the strip still opens the popup with the nearest event
 * and the state (active or idle) at that instant. The strip carries no text of
 * its own.
 *
 * A pure view: every decision (idle spans, nearest event, links, whether a
 * branch can start from a moment) is `viewmodel/activity-strip-vm.ts`; this
 * component draws and routes input, and hands the operator's choices to the
 * caller as callbacks. It reaches no service.
 */

import { Present } from '../common/Present';
import { anchoredPopupPosition } from '../../lib/popup-position';
import { createEffect, createMemo, createSignal, For, onCleanup, Show, type JSX } from 'solid-js';

import {
  canCreateBranch,
  describeState,
  eventLinks,
  nearestEvent,
  stateAt,
  stripSegments,
  type ActivityEvent,
  type ActivityLink,
  type IdleSpan,
} from '../../viewmodel/activity-strip-vm.js';
import { format, t, tn } from '../../l10n';
import { forkHereLabel } from './BranchInsertionPoint.js';

/** How far from an event the pointer still counts as "at" it, in pixels of strip width. */
export const STRIP_REACH_PX = 24;

export interface ActivityStripProps {
  /** The session's span; a running session ends at `nowMs`. */
  startMs: number;
  endMs: number;
  idleSpans: readonly IdleSpan[];
  events: readonly ActivityEvent[];
  /** The moment the operator is viewing (click-to-seek), drawn as a bright marker. */
  viewingMs?: number;
  /** The clock for "N min ago"; the caller's, so a story or test can pin it. */
  nowMs: number;
  /** The session still runs: the strip's right end pulses softly. */
  live?: boolean;
  /**
   * Where the popup opens. The page's strip is the header's top edge, at the
   * top of the viewport, so the default is below it, over the bar and the
   * content; `above` suits a strip at the bottom of a surface.
   */
  placement?: 'above' | 'below';
  /** The operator followed a link of an event (a click on its dot follows its first link). */
  onLink?: (link: ActivityLink, event: ActivityEvent) => void;
  /** The operator asked to start a new session from a moment that has a snapshot. */
  onCreateBranch?: (event: ActivityEvent) => void;
  /**
   * How the strip seeks (`ui.timeline.scrub`, TDP-AREQ7): `click` (the
   * default) seeks on a click or a drag; `hover` previews the moment under the
   * pointer, a click commits it, and leaving the strip cancels the preview.
   * Absent `onScrub`: the strip does not seek.
   */
  scrubMode?: 'click' | 'hover';
  /** A seek: `preview` (hover), `commit` (click or drag), `cancel` (the pointer left). */
  onScrub?: (ms: number | undefined, phase: 'preview' | 'commit' | 'cancel') => void;
  /** The operator switched the scrub mode from the popup. */
  onScrubModeChange?: (mode: 'click' | 'hover') => void;
}

/** The dot of each kind, in the design tokens' tones (they flip with the theme). */
const DOT_CLASS: Record<ActivityEvent['kind'], string> = {
  session_started: 'bg-text-muted',
  session_ended: 'bg-text-muted',
  compaction: 'bg-[var(--lane-7)]/90',
  commit: 'bg-status-success',
  question: 'bg-status-warning',
  sub_agent_started: 'bg-brand-hover',
  turn_end: 'bg-status-neutral',
  moment: 'bg-brand',
};

const clockTime = (ms: number): string =>
  new Date(ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });

/** "3 min ago" / "2 h ago", for the popup's relative time. */
function relativeTime(thenMs: number, nowMs: number): string {
  const minutes = Math.max(0, Math.round((nowMs - thenMs) / 60_000));
  if (minutes < 1) return format(t`just now`);
  if (minutes < 60) {
    return format(
      tn(
        '{$minutes} min ago',
        '{$minutes} min ago',
        { minutes },
        {
          comment: 'minutes: how many minutes ago the event happened',
        },
      ),
    );
  }
  const hours = Math.floor(minutes / 60);
  if (hours < 48) {
    return format(
      tn(
        '{$hours} h ago',
        '{$hours} h ago',
        { hours },
        {
          comment: 'hours: how many hours ago the event happened',
        },
      ),
    );
  }
  const days = Math.floor(hours / 24);
  return format(
    tn(
      '{$days} d ago',
      '{$days} d ago',
      { days },
      {
        comment: 'days: how many days ago the event happened',
      },
    ),
  );
}

/** A dot's accessible name: its label, its clock time and whether it is a fork point. */
function markerName(marker: ActivityEvent, branchPoint: boolean): string {
  const label = marker.label;
  const time = clockTime(marker.tMs);
  return branchPoint
    ? format(
        t({ comment: 'label: the event; time: its clock time' })`${label}, ${time}, fork point`,
      )
    : format(t({ comment: 'label: the event; time: its clock time' })`${label}, ${time}`);
}

/** The scrub mode's name on its toggle (the mode itself is a setting value). */
function scrubModeLabel(mode: 'click' | 'hover'): string {
  return mode === 'click'
    ? format(t({ ctx: 'seek on' })`click`)
    : format(t({ ctx: 'seek on' })`hover`);
}

/** The fork menu's accessible name. */
function momentMenuName(target: ActivityEvent): string {
  const label = target.label;
  return format(t({ comment: 'label: the event the moment belongs to' })`Moment ${label}`);
}

/** The hover popup's width and the fork menu's (`w-64`, `w-32`). */
const POPUP_WIDTH_PX = 256;
const MENU_WIDTH_PX = 128;

export function ActivityStrip(props: ActivityStripProps): JSX.Element {
  let root: HTMLDivElement | undefined;
  let bar: HTMLDivElement | undefined;
  let popup: HTMLDivElement | undefined;
  let menu: HTMLDivElement | undefined;
  const [pointerMs, setPointerMs] = createSignal<number | null>(null);
  const [pointerPct, setPointerPct] = createSignal(0);
  const [focusedEvent, setFocusedEvent] = createSignal<ActivityEvent | null>(null);
  const [open, setOpen] = createSignal(false);
  const [menuEvent, setMenuEvent] = createSignal<ActivityEvent | null>(null);

  const totalMs = () => props.endMs - props.startMs;
  const sortedEvents = createMemo(() => [...props.events].sort((a, b) => a.tMs - b.tMs));
  const segments = createMemo(() =>
    stripSegments({ startMs: props.startMs, endMs: props.endMs, spans: props.idleSpans }),
  );
  const pct = (ms: number) =>
    totalMs() > 0 ? Math.min(100, Math.max(0, ((ms - props.startMs) / totalMs()) * 100)) : 0;

  /** The instant the popup speaks about: the pointer's, or the focused event's. */
  const atMs = () => focusedEvent()?.tMs ?? pointerMs() ?? props.startMs;
  const event = createMemo<ActivityEvent | null>(() => {
    const focused = focusedEvent();
    if (focused) return focused;
    const ms = pointerMs();
    if (ms === null) return null;
    const width = bar?.getBoundingClientRect().width || 1;
    return nearestEvent(sortedEvents(), ms, (STRIP_REACH_PX / width) * totalMs());
  });
  const links = createMemo(() => {
    const current = event();
    return current ? eventLinks(current) : [];
  });
  const state = createMemo(() => stateAt(props.idleSpans, atMs()));
  // The popup is anchored at the event it speaks about, else at the pointer.
  const popupLeftPct = () => {
    const current = event();
    return current ? pct(current.tMs) : pointerPct();
  };
  const below = () => (props.placement ?? 'below') === 'below';

  const visible = () => totalMs() > 0 || props.events.length > 0;

  const scrubMode = () => props.scrubMode ?? 'click';
  /** The strip's time under the pointer, or null over the popup, the menu or nothing. */
  const timeAt = (e: PointerEvent): number | null => {
    const target = e.target as Node | null;
    if (target && (popup?.contains(target) || menu?.contains(target))) return null;
    if (!bar) return null;
    const rect = bar.getBoundingClientRect();
    if (rect.width === 0) return null;
    const fraction = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    setPointerPct(fraction * 100);
    return props.startMs + fraction * totalMs();
  };
  let scrubbing = false;
  let previewing = false;

  const onPointerMove = (e: PointerEvent) => {
    // Moving over the popup or the menu (children of the strip) keeps what they show.
    const ms = timeAt(e);
    if (ms === null) return;
    setFocusedEvent(null);
    setPointerMs(ms);
    setOpen(true);
    if (!props.onScrub) return;
    if (scrubMode() === 'hover') {
      previewing = true;
      props.onScrub(ms, 'preview');
    } else if (scrubbing && (e.buttons & 1) === 1) {
      props.onScrub(ms, 'commit');
    }
  };

  const onPointerDown = (e: PointerEvent) => {
    if (!props.onScrub || e.button !== 0) return;
    // A dot's own click follows its link; the popup and the menu are theirs.
    if ((e.target as Element | null)?.closest?.('button')) return;
    const ms = timeAt(e);
    if (ms === null) return;
    scrubbing = true;
    previewing = false;
    props.onScrub(ms, 'commit');
  };

  const close = () => {
    setOpen(false);
    setPointerMs(null);
    setFocusedEvent(null);
    scrubbing = false;
    // In hover mode, leaving the strip returns the views to where they were.
    if (previewing) {
      previewing = false;
      props.onScrub?.(undefined, 'cancel');
    }
  };

  /** Left and Right step from event to event; the first press goes to the end or the start. */
  const step = (direction: 1 | -1) => {
    const events = sortedEvents();
    if (events.length === 0) return;
    const current = focusedEvent();
    const index = current ? events.findIndex(candidate => candidate.id === current.id) : -1;
    const next =
      index === -1
        ? direction === 1
          ? events[0]!
          : events[events.length - 1]!
        : events[Math.min(events.length - 1, Math.max(0, index + direction))]!;
    setFocusedEvent(next);
    setOpen(true);
  };

  const follow = (link: ActivityLink, linked: ActivityEvent) => {
    props.onLink?.(link, linked);
  };

  /** A dot's click: jump to what the event is about (its first link), when it has one. */
  const jump = (target: ActivityEvent) => {
    const first = eventLinks(target)[0];
    if (first) follow(first, target);
  };

  const onKeyDown = (e: KeyboardEvent) => {
    switch (e.key) {
      case 'ArrowRight':
        e.preventDefault();
        step(1);
        break;
      case 'ArrowLeft':
        e.preventDefault();
        step(-1);
        break;
      case 'Enter': {
        const first = links()[0];
        const current = event();
        if (open() && first && current) {
          e.preventDefault();
          follow(first, current);
        }
        break;
      }
      case 'Escape':
        if (open()) {
          e.preventDefault();
          close();
        }
        break;
    }
  };

  // The Fork here menu closes on Escape and on a press outside it.
  createEffect(() => {
    if (!menuEvent() || typeof document === 'undefined') return;
    const onDown = (e: PointerEvent) => {
      if (menu && e.target instanceof Node && menu.contains(e.target)) return;
      setMenuEvent(null);
    };
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape') {
        e.preventDefault();
        setMenuEvent(null);
      }
    };
    document.addEventListener('pointerdown', onDown, true);
    document.addEventListener('keydown', onKey, true);
    onCleanup(() => {
      document.removeEventListener('pointerdown', onDown, true);
      document.removeEventListener('keydown', onKey, true);
    });
  });

  const createBranch = (target: ActivityEvent) => {
    setMenuEvent(null);
    props.onCreateBranch?.(target);
  };

  /**
   * Where a `width`-wide popup or menu opens (POP-11, the shared helper):
   * centred on the moment at `leftPct`, past the whole top bar the strip
   * edges rather than over its row (the crumb, the title), and kept inside
   * the viewport. Its box reaches back to the strip, a transparent bridge,
   * so the pointer moves into it without leaving the strip.
   */
  const placed = (leftPct: number, width: number): JSX.CSSProperties | undefined => {
    if (!root || !bar) return undefined;
    const strip = root.getBoundingClientRect();
    const track = bar.getBoundingClientRect();
    const position = anchoredPopupPosition(root, width, {
      side: below() ? 'below' : 'above',
      bar: root.closest<HTMLElement>('header') ?? undefined,
      centerX: track.left + (track.width * leftPct) / 100,
    });
    const style: Record<string, string> = {
      left: `${position.left}px`,
      width: `${position.width}px`,
    };
    if (position.top !== undefined) {
      style['top'] = `${strip.bottom}px`;
      style['padding-top'] = `${Math.max(0, position.top - strip.bottom)}px`;
    }
    if (position.bottom !== undefined) {
      const fromBottom = window.innerHeight - strip.top;
      style['bottom'] = `${fromBottom}px`;
      style['padding-bottom'] = `${Math.max(0, position.bottom - fromBottom)}px`;
    }
    return style;
  };

  return (
    <Show when={visible()}>
      <div
        ref={root}
        class="group/strip relative h-2.5 w-full"
        data-testid="activity-strip"
        // The popup is a child, so the pointer moving into it is still inside the strip.
        onPointerLeave={close}
        onPointerMove={onPointerMove}
        onPointerDown={onPointerDown}
        onPointerUp={() => {
          scrubbing = false;
        }}
        data-scrub-mode={props.onScrub ? scrubMode() : undefined}
        onFocusOut={e => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) close();
        }}
      >
        {/* The track is a time axis: its segments, dots and markers sit at
            `left` percentages of the pointer's geometry, so it runs left to
            right in every locale (and its live end is on the right). */}
        <div class="absolute inset-0" dir="ltr">
          <div
            ref={bar}
            class="absolute inset-x-0 top-1/2 h-0.5 -translate-y-1/2 cursor-pointer overflow-hidden rounded-full bg-bdr-interactive/45 transition-[height] duration-base group-hover/strip:h-1 group-focus-within/strip:h-1 focus-ring"
            role="group"
            tabIndex={0}
            aria-label={format(
              t`Session activity: when the task was active and idle. Left and right arrows step between events.`,
            )}
            data-testid="activity-strip-bar"
            onKeyDown={onKeyDown}
            onFocus={() => {
              if (!open()) setOpen(true);
            }}
          >
            <For each={segments()}>
              {segment => (
                <div
                  class={`absolute inset-y-0 transition-colors duration-base ${
                    segment.kind === 'active'
                      ? 'bg-brand/75 group-hover/strip:bg-brand group-focus-within/strip:bg-brand'
                      : 'text-text-muted/70 bg-[repeating-linear-gradient(135deg,currentColor_0_1.5px,transparent_1.5px_4px)] group-hover/strip:text-text-muted group-focus-within/strip:text-text-muted'
                  }`}
                  style={{ left: `${segment.startPct}%`, width: `${segment.widthPct}%` }}
                  data-testid={`activity-strip-${segment.kind}`}
                  data-approximate={segment.approximate ? 'true' : undefined}
                />
              )}
            </For>
          </div>

          {/* The event dots: each a button that grows under the pointer or focus. */}
          <For each={sortedEvents()}>
            {marker => {
              const branchPoint = canCreateBranch(marker);
              const current = () => event()?.id === marker.id || menuEvent()?.id === marker.id;
              return (
                <button
                  type="button"
                  tabIndex={-1}
                  class="absolute top-1/2 z-10 flex h-3 w-3 -translate-x-1/2 -translate-y-1/2 cursor-pointer items-center justify-center rounded-full focus:outline-none"
                  style={{ left: `${pct(marker.tMs)}%` }}
                  aria-label={markerName(marker, branchPoint)}
                  data-testid={`activity-strip-marker-${marker.id}`}
                  data-branch-point={branchPoint ? 'true' : undefined}
                  onClick={() => jump(marker)}
                  onFocus={() => {
                    setFocusedEvent(marker);
                    setOpen(true);
                  }}
                  onKeyDown={e => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      jump(marker);
                    }
                  }}
                  onKeyUp={e => {
                    // Space activates a button on key up; it was handled on key down.
                    if (e.key === ' ') e.preventDefault();
                  }}
                  onContextMenu={e => {
                    if (!branchPoint) return;
                    e.preventDefault();
                    setOpen(false);
                    setMenuEvent(marker);
                  }}
                >
                  <span
                    class={`block rounded-full transition-[transform,opacity] duration-base ease-out ${
                      DOT_CLASS[marker.kind]
                    } ${branchPoint ? 'h-[5px] w-[5px] outline outline-1 outline-offset-1 outline-brand/20 group-hover/strip:outline-brand/40' : 'h-1 w-1'} ${
                      current()
                        ? 'scale-[2] opacity-100 ring-1 ring-surface-page'
                        : 'scale-100 opacity-80 group-hover/strip:scale-125 group-hover/strip:opacity-100 group-focus-within/strip:opacity-100'
                    }`}
                    data-testid={`activity-strip-tick-${marker.id}`}
                    data-kind={marker.kind}
                    data-current={current() ? 'true' : undefined}
                  />
                </button>
              );
            }}
          </For>

          <Show when={props.viewingMs !== undefined}>
            <div
              class="pointer-events-none absolute top-1/2 z-20 flex h-4 -translate-x-1/2 -translate-y-1/2 flex-col items-center"
              style={{ left: `${pct(props.viewingMs!)}%` }}
              data-testid="activity-strip-viewing"
            >
              <span class="h-1.5 w-1.5 rounded-full bg-brand shadow-[0_0_6px_var(--brand-glow)]" />
              <span class="w-px flex-1 bg-brand" />
            </div>
          </Show>

          <Show when={props.live}>
            <span
              class="pointer-events-none absolute end-0 top-1/2 flex h-1.5 w-1.5 -translate-y-1/2 translate-x-1/2"
              data-testid="activity-strip-live"
              aria-hidden="true"
            >
              <span class="absolute inline-flex h-full w-full animate-ping rounded-full bg-brand/60" />
              <span class="relative inline-flex h-1.5 w-1.5 rounded-full bg-brand" />
            </span>
          </Show>
        </div>

        <Show when={open() && !menuEvent()}>
          <div
            ref={popup}
            class="fixed z-40"
            style={placed(popupLeftPct(), POPUP_WIDTH_PX)}
            role="dialog"
            aria-label={format(t`Session activity details`)}
            data-testid="activity-strip-popup"
          >
            <div class="popup-surface px-3 py-2 text-xs backdrop-blur-sm">
              <Present
                when={event()}
                fallback={
                  <div class="text-secondary" data-testid="activity-strip-state">
                    {describeState(state())}
                  </div>
                }
              >
                {current => (
                  <>
                    <div class="flex items-center gap-1.5">
                      <span
                        class={`h-1.5 w-1.5 flex-none rounded-full ${DOT_CLASS[current().kind]}`}
                        aria-hidden="true"
                      />
                      <span
                        class="min-w-0 truncate font-medium text-primary"
                        data-testid="activity-strip-event-label"
                        dir="auto"
                      >
                        {current().label}
                      </span>
                    </div>
                    <div
                      class="mt-0.5 tabular-nums text-muted"
                      data-testid="activity-strip-event-time"
                    >
                      {clockTime(current().tMs)} · {relativeTime(current().tMs, props.nowMs)}
                    </div>
                    <div class="mt-1 text-secondary" data-testid="activity-strip-state">
                      {describeState(state())}
                    </div>
                    <Show when={links().length > 0}>
                      <ul class="mt-1.5 flex flex-col gap-1">
                        <For each={links()}>
                          {link => (
                            <li>
                              <button
                                type="button"
                                class="text-brand hover:underline focus-visible:underline focus-ring"
                                data-testid={`activity-strip-link-${link.kind}`}
                                onClick={() => follow(link, current())}
                              >
                                {link.label}
                              </button>
                            </li>
                          )}
                        </For>
                      </ul>
                    </Show>
                    <Show when={canCreateBranch(current())}>
                      <div class="mt-1.5 border-t border-bdr pt-1.5">
                        <div
                          class="mb-1 text-[11px] text-secondary"
                          data-testid="activity-strip-branch-point"
                        >
                          {format(t`Fork point · right-click the dot`)}
                        </div>
                        <button
                          type="button"
                          class="btn btn-secondary btn-sm"
                          data-testid="activity-strip-create-branch"
                          onClick={() => props.onCreateBranch?.(current())}
                        >
                          {forkHereLabel()}
                        </button>
                        <p class="mt-1 text-muted">
                          {format(
                            t`Starts a new session from this moment’s files and conversation.`,
                          )}
                        </p>
                      </div>
                    </Show>
                  </>
                )}
              </Present>
              <Show when={props.onScrub && props.onScrubModeChange}>
                <div
                  class="mt-1.5 flex items-center gap-1 border-t border-bdr pt-1.5 text-xs text-muted"
                  data-testid="activity-strip-scrub-mode"
                >
                  <span>{format(t`Seek on`)}</span>
                  <For each={['click', 'hover'] as const}>
                    {mode => (
                      <button
                        type="button"
                        class="inline-flex h-6 items-center rounded px-2"
                        classList={{
                          'bg-brand/15 text-brand': scrubMode() === mode,
                          'hover:text-primary': scrubMode() !== mode,
                        }}
                        aria-pressed={scrubMode() === mode}
                        data-testid={`activity-strip-scrub-${mode}`}
                        onPointerDown={e => e.stopPropagation()}
                        onClick={() => props.onScrubModeChange?.(mode)}
                      >
                        {scrubModeLabel(mode)}
                      </button>
                    )}
                  </For>
                </div>
              </Show>
            </div>
          </div>
        </Show>

        <Present when={menuEvent()}>
          {target => (
            <div
              ref={menu}
              class="fixed z-50"
              style={placed(pct(target().tMs), MENU_WIDTH_PX)}
              role="menu"
              aria-label={momentMenuName(target())}
              data-testid="activity-strip-context-menu"
            >
              <div class="popup-surface p-1 backdrop-blur-sm">
                <button
                  type="button"
                  role="menuitem"
                  class="w-full whitespace-nowrap rounded px-2.5 py-1 text-start text-xs font-medium text-brand transition-colors hover:bg-brand/10 focus-visible:bg-brand/10 focus-visible:outline-none"
                  data-testid="activity-strip-context-create-branch"
                  ref={element => queueMicrotask(() => element.focus())}
                  onClick={() => createBranch(target())}
                >
                  {forkHereLabel()}
                </button>
              </div>
            </div>
          )}
        </Present>
      </div>
    </Show>
  );
}
