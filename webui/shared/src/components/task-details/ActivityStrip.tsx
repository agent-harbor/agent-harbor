/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7 (specs/WebUI-Task-Details-Page.md): the session timeline as a
 * discreet activity strip, the bottom edge of the task header. One thin bar
 * over the session's span: active time solid, idle time hatched. Events are
 * ticks above the bar. Hovering or focusing the strip opens a popup with the
 * nearest event, the state at that instant and the links to what the event is
 * about. The strip never carries text of its own.
 *
 * A pure view: every decision (idle spans, nearest event, links, whether a
 * branch can start from a moment) is `viewmodel/activity-strip-vm.ts`; this
 * component draws and routes input, and hands the operator's choices to the
 * caller as callbacks. It reaches no service.
 */

import { Present } from '../common/Present';
import { createMemo, createSignal, For, Show, type JSX } from 'solid-js';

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
  /** The operator followed a link of an event. */
  onLink?: (link: ActivityLink, event: ActivityEvent) => void;
  /** The operator asked to start a new session from a moment that has a snapshot. */
  onCreateBranch?: (event: ActivityEvent) => void;
}

const TICK_CLASS: Record<ActivityEvent['kind'], string> = {
  session_started: 'bg-cyan-300',
  session_ended: 'bg-cyan-300',
  compaction: 'bg-violet-400',
  commit: 'bg-green-400',
  question: 'bg-amber-400',
  sub_agent_started: 'bg-sky-400',
  turn_end: 'bg-gray-400',
  moment: 'bg-cyan-400',
};

/** "3 min ago" / "2 h ago", for the popup's relative time. */
function relativeTime(thenMs: number, nowMs: number): string {
  const minutes = Math.max(0, Math.round((nowMs - thenMs) / 60_000));
  if (minutes < 1) return 'just now';
  if (minutes < 60) return `${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  return hours < 48 ? `${hours} h ago` : `${Math.floor(hours / 24)} d ago`;
}

const clockTime = (ms: number): string =>
  new Date(ms).toLocaleTimeString(undefined, { hour: '2-digit', minute: '2-digit' });

export function ActivityStrip(props: ActivityStripProps): JSX.Element {
  let bar: HTMLDivElement | undefined;
  const [pointerMs, setPointerMs] = createSignal<number | null>(null);
  const [pointerPct, setPointerPct] = createSignal(0);
  const [focusedEvent, setFocusedEvent] = createSignal<ActivityEvent | null>(null);
  const [open, setOpen] = createSignal(false);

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
    const t = pointerMs();
    if (t === null) return null;
    const width = bar?.getBoundingClientRect().width || 1;
    return nearestEvent(sortedEvents(), t, (STRIP_REACH_PX / width) * totalMs());
  });
  const links = createMemo(() => {
    const current = event();
    return current ? eventLinks(current) : [];
  });
  const state = createMemo(() => stateAt(props.idleSpans, atMs()));
  const popupLeftPct = () => (focusedEvent() ? pct(focusedEvent()!.tMs) : pointerPct());

  const visible = () => totalMs() > 0 || props.events.length > 0;

  const onPointerMove = (e: PointerEvent) => {
    if (!bar) return;
    const rect = bar.getBoundingClientRect();
    if (rect.width === 0) return;
    const fraction = Math.min(1, Math.max(0, (e.clientX - rect.left) / rect.width));
    setFocusedEvent(null);
    setPointerPct(fraction * 100);
    setPointerMs(props.startMs + fraction * totalMs());
    setOpen(true);
  };

  const close = () => {
    setOpen(false);
    setPointerMs(null);
    setFocusedEvent(null);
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

  return (
    <Show when={visible()}>
      <div
        class="relative h-4 w-full"
        data-testid="activity-strip"
        // The popup is a child, so the pointer moving into it is still inside the strip.
        onPointerLeave={close}
        onPointerMove={onPointerMove}
        onFocusOut={e => {
          if (!e.currentTarget.contains(e.relatedTarget as Node | null)) close();
        }}
      >
        <div
          ref={bar}
          class="absolute inset-x-0 bottom-0 h-1.5 cursor-crosshair overflow-hidden rounded-sm bg-surface-hover/40 focus-visible:outline focus-visible:outline-2 focus-visible:outline-cyan-400"
          role="group"
          tabIndex={0}
          aria-label="Session activity: when the task was active and idle. Left and right arrows step between events."
          data-testid="activity-strip-bar"
          onKeyDown={onKeyDown}
          onFocus={() => {
            if (!open()) setOpen(true);
          }}
        >
          <For each={segments()}>
            {segment => (
              <div
                class={`absolute inset-y-0 ${
                  segment.kind === 'active'
                    ? 'bg-cyan-400/80'
                    : 'bg-[repeating-linear-gradient(135deg,rgba(148,163,184,0.55)_0_2px,transparent_2px_5px)]'
                }`}
                style={{ left: `${segment.startPct}%`, width: `${segment.widthPct}%` }}
                data-testid={`activity-strip-${segment.kind}`}
                data-approximate={segment.approximate ? 'true' : undefined}
              />
            )}
          </For>
          <Show when={props.viewingMs !== undefined}>
            <div
              class="absolute inset-y-0 w-0.5 bg-white"
              style={{ left: `${pct(props.viewingMs!)}%` }}
              data-testid="activity-strip-viewing"
            />
          </Show>
        </div>

        {/* Event ticks sit above the bar and take no pointer input of their own. */}
        <For each={sortedEvents()}>
          {tick => (
            <div
              class={`pointer-events-none absolute bottom-1.5 h-1.5 w-px ${TICK_CLASS[tick.kind]} ${
                event()?.id === tick.id ? 'h-2.5 w-0.5' : ''
              }`}
              style={{ left: `${pct(tick.tMs)}%` }}
              data-testid={`activity-strip-tick-${tick.id}`}
              data-kind={tick.kind}
            />
          )}
        </For>

        <Show when={open()}>
          <div
            class="absolute bottom-full z-40 mb-0.5 w-64 -translate-x-1/2 rounded-md border border-bdr bg-surface-card p-2 text-xs shadow-lg"
            style={{ left: `clamp(8rem, ${popupLeftPct()}%, calc(100% - 8rem))` }}
            role="dialog"
            aria-label="Session activity details"
            data-testid="activity-strip-popup"
          >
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
                  <div class="font-medium text-primary" data-testid="activity-strip-event-label">
                    {current().label}
                  </div>
                  <div class="text-muted" data-testid="activity-strip-event-time">
                    {clockTime(current().tMs)} · {relativeTime(current().tMs, props.nowMs)}
                  </div>
                  <div class="mt-1 text-secondary" data-testid="activity-strip-state">
                    {describeState(state())}
                  </div>
                  <ul class="mt-1.5 flex flex-col gap-1">
                    <For each={links()}>
                      {link => (
                        <li>
                          <button
                            type="button"
                            class="text-cyan-400 hover:underline focus-visible:underline"
                            data-testid={`activity-strip-link-${link.kind}`}
                            onClick={() => follow(link, current())}
                          >
                            {link.label}
                          </button>
                        </li>
                      )}
                    </For>
                  </ul>
                  <Show when={canCreateBranch(current())}>
                    <div class="mt-1.5 border-t border-bdr pt-1.5">
                      <button
                        type="button"
                        class="rounded bg-cyan-500/20 px-2 py-0.5 text-cyan-300 hover:bg-cyan-500/30"
                        data-testid="activity-strip-create-branch"
                        onClick={() => props.onCreateBranch?.(current())}
                      >
                        Create Branch
                      </button>
                      <p class="mt-1 text-muted">
                        Starts a new session from this moment’s files and conversation.
                      </p>
                    </div>
                  </Show>
                </>
              )}
            </Present>
          </div>
        </Show>
      </div>
    </Show>
  );
}
