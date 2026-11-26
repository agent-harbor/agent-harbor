/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A terminal viewer that goes away right after resetting its terminal raises
 * no error from xterm's frame work (lib/terminal-dispose.ts, xterm.js issue
 * 5011). The preview resets its terminal before writing a moment; xterm 5.5's
 * viewport then queues a `syncScrollArea` frame it cannot cancel. Disposed
 * before that frame, the terminal threw `Cannot read properties of undefined
 * (reading 'dimensions')` from the frame callback, after the test that
 * unmounted it had passed (vitest's run then exited 1).
 *
 * Real xterm, real Solid rendering in jsdom; the keyframe client is a stub
 * answering one invented moment, since what is under test is the viewer's
 * teardown, not the keyframe store. `matchMedia` (which jsdom lacks and xterm
 * asks for the device pixel ratio) answers "no match".
 */

import { cleanup, render } from '@solidjs/testing-library';
import { afterEach, beforeAll, describe, expect, it } from 'vitest';
import type { TerminalAtMoment } from '@agent-harbor/webui-shared/lib/terminal-keyframes';

import { TerminalSeekPreview } from '../components/task-details/TerminalSeekPreview';

const MOMENT: TerminalAtMoment = {
  atMs: 2_000,
  keyframe: { index: 0, tMs: 1_000, byteOff: 0, cols: 80, rows: 24, screen: '' },
  screen: '\x1bc$ make test\r\nok\r\n',
  output: [],
};

function frames(count: number): Promise<void> {
  return new Promise(resolve => {
    const step = (left: number) =>
      left === 0 ? resolve() : requestAnimationFrame(() => step(left - 1));
    step(count);
  });
}

/** Polls each task (well inside one animation frame) until `check` holds. */
async function waitFor(check: () => boolean, ms = 5_000): Promise<void> {
  const until = Date.now() + ms;
  while (!check()) {
    if (Date.now() > until) throw new Error('timed out');
    await new Promise(resolve => setTimeout(resolve, 0));
  }
}

beforeAll(() => {
  if (!window.matchMedia) {
    window.matchMedia = ((query: string) => ({
      matches: false,
      media: query,
      onchange: null,
      addListener: () => undefined,
      removeListener: () => undefined,
      addEventListener: () => undefined,
      removeEventListener: () => undefined,
      dispatchEvent: () => false,
    })) as unknown as typeof window.matchMedia;
  }
});

describe('a terminal viewer unmounted with a frame pending', () => {
  afterEach(() => cleanup());

  it('raises no error from xterm after it is gone', async () => {
    const errors: unknown[] = [];
    const onWindowError = (event: ErrorEvent) => errors.push(event.error ?? event.message);
    const onProcessError = (error: unknown) => errors.push(error);
    window.addEventListener('error', onWindowError);
    process.on('uncaughtException', onProcessError);
    try {
      for (let round = 0; round < 3; round++) {
        let asked = false;
        const view = render(() => (
          <TerminalSeekPreview
            atMs={MOMENT.atMs}
            load={async () => {
              asked = true;
              return MOMENT;
            }}
            bare
          />
        ));
        // xterm is imported, opened, asked for the moment and reset in one
        // task; the viewer is gone before the frame that reset queued.
        await waitFor(() => asked);
        view.unmount();
      }
      await frames(4);
      await new Promise(resolve => setTimeout(resolve, 50));
      expect(errors).toEqual([]);
    } finally {
      window.removeEventListener('error', onWindowError);
      process.off('uncaughtException', onProcessError);
    }
  });
});
