/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The activity strip scrubbing the TUI and the GUI (specs/WebUI-Task-Details-
 * Page.md, TDP-AREQ7), over long synthetic sessions: the budgets' workload
 * (webui/e2e-tests/tests/task-details/e2e_timeline_scrub_budget.spec.ts).
 *
 * - `OneHourTerminal`: an hour of terminal output (a line every 100 ms) with
 *   its keyframes every 2 s. Hovering the strip previews the terminal at the
 *   pointer's moment (hover mode); leaving it returns to live.
 * - `FiveThousandEvents`: a feed of 5,000 events; a click on the strip
 *   scrolls the feed to the row of that moment and outlines it (click mode).
 *
 * The terminal's keyframes are built by construction (a line-scrolling screen
 * is its last lines), as a recording's would be, so the story needs no
 * terminal emulator to make them.
 */

import { Show, createMemo, createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';

import type { SessionEvent } from '@agent-harbor/rest-client';
import {
  createKeyframeClient,
  keyframesFromFrames,
  type RecordedFrame,
  type RecordedKeyframes,
} from '@agent-harbor/webui-shared/lib/terminal-keyframes';

import { ActivityStrip } from '@agent-harbor/webui-shared/components/task-details/ActivityStrip';
import { ActivityFeed } from './ActivityFeed';
import { TerminalSeekPreview } from './TerminalSeekPreview';

const meta = {
  title: 'Components/TaskDetails/TimelineScrub',
  // The accessibility audit runs on the main thread after each render; the
  // budgets measure the scrub alone (the views have their own a11y stories).
  parameters: { layout: 'fullscreen', a11y: { disable: true, test: 'off' } },
} satisfies Meta;

export default meta;
type Story = StoryObj;

const START = Date.UTC(2026, 10, 19, 9, 0, 0);
const HOUR = 3_600_000;
const ROWS = 24;
const COLS = 100;

/** An hour of output: a line every 100 ms; keyframes every 2 s, by construction. */
function oneHour(): { frames: RecordedFrame[]; keyframes: RecordedKeyframes } {
  const frames: RecordedFrame[] = [
    { type: 'terminal_resize', cols: COLS, rows: ROWS, timestamp: START },
  ];
  const keyframes: RecordedKeyframes['keyframes'] = [];
  const lines: string[] = [];
  let off = 0;
  for (let i = 0; i < HOUR / 100; i++) {
    const t = START + 1 + i * 100;
    if (i % 20 === 0) {
      // The screen before line i: the last ROWS - 1 lines, the cursor below them.
      const shown = lines.slice(-(ROWS - 1));
      keyframes.push({
        index: keyframes.length,
        tMs: t,
        byteOff: off,
        cols: COLS,
        rows: ROWS,
        screen: `\x1bc${shown.map(line => `${line}\r\n`).join('')}`,
      });
    }
    const line = `\x1b[36m${String(i).padStart(6, '0')}\x1b[0m ${new Date(t).toISOString().slice(11, 23)} building step ${i % 97} of the long session`;
    lines.push(line);
    const data = `${line}\r\n`;
    frames.push({ type: 'terminal', encoding: 'base64', data: btoa(data), timestamp: t });
    off += data.length;
  }
  return { frames, keyframes: { intervalMs: 2000, intervalBytes: 65536, keyframes } };
}

export const OneHourTerminal: Story = {
  render: () => {
    const { frames, keyframes } = oneHour();
    const client = createKeyframeClient(keyframesFromFrames('one-hour', frames, keyframes));
    const [preview, setPreview] = createSignal<number>();
    const [seek, setSeek] = createSignal<number>();
    const moment = () => preview() ?? seek();
    return (
      <div class="flex h-screen flex-col bg-surface-page" data-testid="scrub-story">
        <div class="px-4 pt-3">
          <ActivityStrip
            startMs={START}
            endMs={START + HOUR}
            idleSpans={[]}
            events={[]}
            nowMs={START + HOUR}
            scrubMode="hover"
            onScrub={(ms, phase) => {
              if (phase === 'preview') setPreview(ms);
              else if (phase === 'commit' && ms !== undefined) {
                setPreview(undefined);
                setSeek(ms);
              } else setPreview(undefined);
            }}
            {...(moment() !== undefined ? { viewingMs: moment()! } : {})}
          />
        </div>
        <div class="relative min-h-0 flex-1" data-testid="scrub-terminal">
          <Show
            when={moment() !== undefined}
            fallback={
              <div class="p-4 text-sm text-muted" data-testid="scrub-live">
                Live (hover the strip to preview a moment)
              </div>
            }
          >
            <TerminalSeekPreview
              atMs={moment()!}
              load={ms => client.at(ms)}
              committed={seek() !== undefined && preview() === undefined}
              onBackToLive={() => {
                setPreview(undefined);
                setSeek(undefined);
              }}
            />
          </Show>
        </div>
      </div>
    );
  },
};

/** 5,000 events: 2,500 commands, each a call and its result, one second apart. */
function fiveThousand(): SessionEvent[] {
  const events: unknown[] = [{ type: 'user_input', content: 'Run every step', timestamp: START }];
  for (let i = 0; i < 2500; i++) {
    const at = START + 1000 * (i + 1);
    const id = `call-${i}`;
    events.push(
      {
        type: 'tool_use',
        tool_name: 'Bash',
        tool_args: { command: `make step-${i}` },
        tool_execution_id: id,
        timestamp: at,
      },
      {
        type: 'tool_result',
        tool_name: 'Bash',
        tool_output: `step ${i}: ok`,
        tool_execution_id: id,
        status: 'completed',
        timestamp: at + 300,
      },
    );
  }
  return events.map(event => ({
    ...(event as object),
    sessionId: 'five-thousand',
  })) as SessionEvent[];
}

export const FiveThousandEvents: Story = {
  render: () => {
    const events = fiveThousand();
    const end = START + 1000 * 2501;
    const [seek, setSeek] = createSignal<number>();
    const viewing = createMemo(() => seek());
    return (
      <div class="flex h-screen flex-col bg-surface-page" data-testid="scrub-story">
        <div class="px-4 pt-3">
          <ActivityStrip
            startMs={START}
            endMs={end}
            idleSpans={[]}
            events={[]}
            nowMs={end}
            scrubMode="click"
            onScrub={(ms, phase) => {
              if (phase === 'commit' && ms !== undefined) setSeek(ms);
            }}
            {...(viewing() !== undefined ? { viewingMs: viewing()! } : {})}
          />
        </div>
        <ActivityFeed
          sessionId="five-thousand"
          sessionStatus="completed"
          initialEvents={events}
          initialEventsOwnerSessionId="five-thousand"
          subscribeToSessionEvents={() => () => {}}
          verbosity={2}
          class="min-h-0 flex-1"
          focusTimestampMs={seek()}
        />
      </div>
    );
  },
};
