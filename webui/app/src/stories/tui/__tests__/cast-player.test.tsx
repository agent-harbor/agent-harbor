/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * WTA-AREQ16: the player draws the screen as it was at the scrubber's time —
 * seeking back gives what playing up to that time gives — and resizes where
 * the session did.
 *
 * Mock justification: xterm.js needs a canvas, so the terminal is a recorder
 * of the writes, resets and resizes it receives; what is under test is which
 * output the player writes for a time.
 */

import { fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { describe, expect, it, vi } from 'vitest';

import { CastPlayer } from '../CastPlayer';
import type { TermCast } from '../cast';

interface Recorder {
  /** The output since the last reset (what the screen shows). */
  screen: string;
  sizes: string[];
}
const terminals: Recorder[] = [];
vi.mock('@xterm/xterm', () => ({
  Terminal: class {
    options: Record<string, unknown> = {};
    record: Recorder = { screen: '', sizes: [] };
    constructor(opts: { cols: number; rows: number }) {
      this.record.sizes.push(`${opts.cols}x${opts.rows}`);
      terminals.push(this.record);
    }
    open(): void {}
    write(data: string, done?: () => void): void {
      this.record.screen += data;
      done?.();
    }
    reset(): void {
      this.record.screen = '';
    }
    resize(cols: number, rows: number): void {
      this.record.sizes.push(`${cols}x${rows}`);
    }
    dispose(): void {}
  },
}));

const cast: TermCast = {
  cols: 80,
  rows: 24,
  events: [
    { t: 0, data: 'a' },
    { t: 1, data: 'b' },
    { t: 2, resize: { cols: 100, rows: 30 } },
    { t: 3, data: 'c' },
  ],
  marks: [{ t: 1, label: 'tool: Bash' }],
};

function seek(t: number) {
  fireEvent.input(screen.getByTestId('cast-scrubber'), { target: { value: String(t) } });
}

describe('CastPlayer (WTA-AREQ16)', () => {
  it('seeking forward and back draws the screen of that time', async () => {
    terminals.length = 0;
    render(() => <CastPlayer cast={cast} autoplay={false} />);
    await waitFor(() => expect(terminals[0]?.screen).toBe('a'));
    seek(3.5);
    expect(terminals[0]!.screen).toBe('abc');
    expect(terminals[0]!.sizes.at(-1)).toBe('100x30');
    seek(1.2);
    // Back: replayed from the start at the cast's size, up to the time.
    expect(terminals[0]!.screen).toBe('ab');
    expect(terminals[0]!.sizes.at(-1)).toBe('80x24');
    expect(screen.getByTestId('cast-time').textContent).toBe('0:01 / 0:03');
  });

  it('a mark seeks to its time and pauses', async () => {
    terminals.length = 0;
    render(() => <CastPlayer cast={cast} autoplay={false} startAt={3} />);
    await waitFor(() => expect(terminals[0]?.screen).toBe('abc'));
    fireEvent.click(screen.getByRole('button', { name: 'Go to tool: Bash' }));
    expect(terminals[0]!.screen).toBe('ab');
    expect(screen.getByTestId('cast-play').textContent).toBe('Play');
  });

  it('plays to the end and stops', async () => {
    terminals.length = 0;
    render(() => (
      <CastPlayer
        cast={{ ...cast, events: cast.events.map(e => ({ ...e, t: e.t / 100 })), marks: [] }}
      />
    ));
    await waitFor(() => expect(terminals[0]?.screen).toBe('abc'), { timeout: 5_000 });
    await waitFor(() => expect(screen.getByTestId('cast-play').textContent).toBe('Play'));
  });

  it('writes only the cast bytes, even between events that split an escape sequence', async () => {
    terminals.length = 0;
    // A PTY read can end inside a colour sequence; the next event finishes it.
    const split: TermCast = {
      cols: 80,
      rows: 24,
      events: [
        { t: 0, data: 'x\u001b[38;2;' },
        { t: 1, data: '20;20;20my' },
      ],
      marks: [],
    };
    render(() => <CastPlayer cast={split} autoplay={false} />);
    await waitFor(() => expect(terminals[0]?.screen).toBe('x\u001b[38;2;'));
    seek(1.5);
    expect(terminals[0]!.screen).toBe('x\u001b[38;2;20;20;20my');
  });
});
