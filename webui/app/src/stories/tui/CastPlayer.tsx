/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plays a terminal session over time in a story (WTA-AREQ16): the stories'
 * read-only terminal at the cast's size, with play/pause, a scrubber marked
 * at the cast's marks, speed, and the time. Seeking draws the screen as it was
 * at that time (a seek back replays from the start, which is what a terminal
 * needs to rebuild its screen).
 */

import { For, createEffect, createSignal, on, onCleanup, onMount, type JSX } from 'solid-js';
import { disposeTerminal } from '../../lib/terminal-dispose';
import { castDuration, eventsUpTo, type TermCast } from './cast';
import { openStoryTerminal, storyTerminalTheme, type XtermLike } from './story-terminal';
import type { TerminalPalette } from './terminal-palettes';

export interface CastPlayerProps {
  cast: TermCast;
  palette?: TerminalPalette | undefined;
  /** Start playing on mount (default true). */
  autoplay?: boolean;
  /** Where to start, in seconds (default 0; past the end: the end). */
  startAt?: number;
  testId?: string;
}

export const PLAYER_SPEEDS = [0.5, 1, 2, 4, 8] as const;

function clock(seconds: number): string {
  const whole = Math.max(0, Math.floor(seconds));
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}`;
}

export function CastPlayer(props: CastPlayerProps): JSX.Element {
  let host!: HTMLDivElement;
  const [term, setTerm] = createSignal<XtermLike>();
  const [time, setTime] = createSignal(0);
  const [playing, setPlaying] = createSignal(props.autoplay ?? true);
  const [speed, setSpeed] = createSignal<number>(1);
  const duration = () => castDuration(props.cast);
  let written = 0;
  let disposed = false;
  let frame = 0;

  onMount(async () => {
    const created = await openStoryTerminal(
      host,
      { cols: props.cast.cols, rows: props.cast.rows, palette: props.palette },
      () => disposed,
    );
    if (!created) return;
    setTime(Math.min(props.startAt ?? 0, duration()));
    setTerm(created);
  });

  /** Writes the events from `written` up to `count`, resizing where the cast does. */
  const advance = (current: XtermLike, count: number) => {
    let chunk = '';
    for (; written < count; written++) {
      const event = props.cast.events[written]!;
      if (event.resize) {
        if (chunk) current.write(chunk);
        chunk = '';
        current.resize(event.resize.cols, event.resize.rows);
      } else chunk += event.data;
    }
    if (chunk) current.write(chunk);
  };

  /** Draws the screen as of `t`: forward from what is written, or again from the start. */
  const drawAt = (current: XtermLike, t: number) => {
    const count = eventsUpTo(props.cast, t);
    if (count < written) {
      current.reset();
      current.resize(props.cast.cols, props.cast.rows);
      written = 0;
    }
    // Only the cast's own bytes: an event can end inside an escape sequence,
    // and anything written between two events would break it and print its
    // tail as text (the terminal hides its cursor through its options).
    advance(current, count);
  };

  createEffect(() => {
    const current = term();
    if (current) drawAt(current, time());
  });

  // A new cast (another scenario or UI) starts over.
  createEffect(
    on(
      () => props.cast,
      () => {
        const current = term();
        if (!current) return;
        written = Number.POSITIVE_INFINITY;
        setTime(Math.min(props.startAt ?? 0, duration()));
        drawAt(current, time());
      },
      { defer: true },
    ),
  );

  createEffect(() => {
    const current = term();
    if (current) current.options['theme'] = storyTerminalTheme(props.palette);
  });

  // The playback clock: advances by real time × speed while playing.
  createEffect(() => {
    if (!playing() || !term()) return;
    let last = performance.now();
    const tick = (now: number) => {
      const next = time() + ((now - last) / 1000) * speed();
      last = now;
      if (next >= duration()) {
        setTime(duration());
        setPlaying(false);
        return;
      }
      setTime(next);
      frame = requestAnimationFrame(tick);
    };
    frame = requestAnimationFrame(tick);
    onCleanup(() => cancelAnimationFrame(frame));
  });

  onCleanup(() => {
    disposed = true;
    cancelAnimationFrame(frame);
    const current = term();
    if (current) disposeTerminal(current);
  });

  const togglePlay = () => {
    if (!playing() && time() >= duration()) setTime(0);
    setPlaying(!playing());
  };

  return (
    <div class="inline-flex flex-col gap-2" data-testid={props.testId ?? 'cast-player'}>
      <div
        ref={host}
        class="inline-block"
        data-cols={props.cast.cols}
        data-rows={props.cast.rows}
      />
      <div class="flex items-center gap-3 rounded-md bg-surface-card px-3 py-2 text-xs text-primary">
        <button
          type="button"
          class="min-w-14 rounded bg-surface-inset px-2 py-1 font-medium hover:bg-surface-hover"
          aria-label={playing() ? 'Pause' : 'Play'}
          data-testid="cast-play"
          onClick={togglePlay}
        >
          {playing() ? 'Pause' : 'Play'}
        </button>
        <div class="relative flex-1">
          <input
            type="range"
            class="w-full"
            min={0}
            max={duration()}
            step={0.05}
            value={time()}
            aria-label="Session time"
            data-testid="cast-scrubber"
            onInput={event => {
              setPlaying(false);
              setTime(Number(event.currentTarget.value));
            }}
          />
          <For each={props.cast.marks}>
            {mark => (
              <button
                type="button"
                class="absolute -top-1 h-2 w-1 rounded-sm bg-accent"
                style={{ left: `${duration() ? (mark.t / duration()) * 100 : 0}%` }}
                title={`${clock(mark.t)} ${mark.label}`}
                aria-label={`Go to ${mark.label}`}
                onClick={() => {
                  setPlaying(false);
                  setTime(mark.t);
                }}
              />
            )}
          </For>
        </div>
        <span class="font-mono tabular-nums text-muted" data-testid="cast-time">
          {clock(time())} / {clock(duration())}
        </span>
        <select
          class="rounded bg-surface-inset px-1 py-1"
          aria-label="Speed"
          value={String(speed())}
          onChange={event => setSpeed(Number(event.currentTarget.value))}
        >
          <For each={PLAYER_SPEEDS}>{value => <option value={String(value)}>{value}×</option>}</For>
        </select>
      </div>
    </div>
  );
}
