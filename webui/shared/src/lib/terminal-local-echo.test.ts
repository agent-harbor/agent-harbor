// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Test justification (AGENTS.md "Mocks must be justified"):
//
// - `ScreenModel` is a fake of the xterm grid. It is justified because the
//   predictor's correctness claim is about the cells a terminal ends up
//   showing, and a real xterm needs a DOM. The fake interprets only the
//   sequences the predictor emits (CUB `CSI n D`, ECH `CSI n X`, SGR `CSI n m`)
//   plus printable text, so every assertion about the final screen depends on
//   the bytes the predictor actually produced.
// - Latency is injected by a fake clock: each keystroke and each server echo
//   carries an explicit timestamp. That is justified because the adaptive
//   threshold is a function of measured round-trip time, and a wall-clock test
//   would be flaky at the 30 ms boundary the spec pins.
// - The server is a scripted echo. It is justified because the agent's real
//   output is non-deterministic; fixtures of real Claude Code and Codex output
//   are a later milestone step (see the milestone file, M3).
//
// Design reference: VS Code's terminal typeahead (MIT, Copyright (c) Microsoft
// Corporation, `src/vs/workbench/contrib/terminalContrib/typeAhead/browser/
// terminalTypeAheadAddon.ts`). Thresholds follow its defaults.

import { describe, expect, it } from 'vitest';

import { LocalEchoPredictor, type LocalEchoOptions } from './terminal-local-echo';

const DIM_ON = '\x1b[2m';
const DIM_OFF = '\x1b[22m';
const COLS = 80;

/** Minimal grid that interprets only the sequences the predictor emits. */
class ScreenModel {
  private readonly cells: string[] = [];
  x = 0;

  apply(bytes: string): void {
    // eslint-disable-next-line no-control-regex -- a CSI token starts with ESC
    for (const token of bytes.match(/\x1b\[[0-9;?]*[A-Za-z]|[\s\S]/g) ?? []) {
      // eslint-disable-next-line no-control-regex -- the same token, anchored
      const csi = /^\x1b\[([0-9]*)([A-Za-z])$/.exec(token);
      if (csi) {
        const n = Math.max(1, Number(csi[1] || 1));
        if (csi[2] === 'D') {
          this.x = Math.max(0, this.x - n);
        } else if (csi[2] === 'X') {
          for (let i = 0; i < n; i += 1) this.cells[this.x + i] = ' ';
        }
        continue; // SGR and anything else does not change the grid
      }
      this.cells[this.x] = token;
      this.x += 1;
    }
  }

  text(): string {
    const row = Array.from({ length: this.cells.length }, (_, i) => this.cells[i] ?? ' ');
    return row.join('').trimEnd();
  }
}

function predictor(overrides: Partial<LocalEchoOptions> = {}): LocalEchoPredictor {
  return new LocalEchoPredictor({ enabled: true, ...overrides });
}

interface SessionResult {
  predictor: LocalEchoPredictor;
  /** The screen the user sees: local writes plus the scripted server echo. */
  screen: ScreenModel;
  /** What `input` wrote locally for each keystroke, in order. */
  localWrites: string[];
}

/**
 * Drive a predictor with a keystroke-by-keystroke session. Each typed character
 * is echoed by the scripted server `latencyMs` after it was sent, one chunk per
 * character. Every local write goes through `screen`.
 */
function typeWithLatency(
  text: string,
  latencyMs: number,
  options: { keyGapMs?: number; overrides?: Partial<LocalEchoOptions> } = {},
): SessionResult {
  const keyGapMs = options.keyGapMs ?? 10;
  const p = predictor(options.overrides);
  const screen = new ScreenModel();
  const localWrites: string[] = [];
  const events: { at: number; run: () => void }[] = [];

  [...text].forEach((ch, i) => {
    const sentAt = i * keyGapMs;
    events.push({
      at: sentAt,
      run: () => {
        const write = p.input(ch, sentAt, { col: screen.x, cols: COLS, atLineEnd: true });
        localWrites.push(write);
        screen.apply(write);
      },
    });
    events.push({
      at: sentAt + latencyMs,
      run: () => {
        const { prefix, suffix } = p.output(ch, sentAt + latencyMs, {
          col: screen.x,
          cols: COLS,
          atLineEnd: true,
        });
        screen.apply(prefix + ch + suffix);
      },
    });
  });
  events.sort((a, b) => a.at - b.at);
  for (const event of events) event.run();

  return { predictor: p, screen, localWrites };
}

/** Feed `count` single-character round trips of `latencyMs`, starting at `startAt`. */
function roundTrips(
  p: LocalEchoPredictor,
  latencyMs: number,
  count: number,
  startAt: number,
): number {
  let at = startAt;
  for (let i = 0; i < count; i += 1) {
    p.input('k', at, { col: 0, cols: COLS, atLineEnd: true });
    p.output('k', at + latencyMs, { col: 0, cols: COLS, atLineEnd: true });
    at += latencyMs + 1;
  }
  return at;
}

describe('LocalEchoPredictor', () => {
  it('makes no prediction when the measured echo RTT is under the threshold', () => {
    // 10 ms echo against the 30 ms default threshold: nothing is ever written.
    const { predictor: p, localWrites, screen } = typeWithLatency('hello world', 10);

    expect(p.isShowing(1_000)).toBe(false);
    expect(localWrites.every(write => write === '')).toBe(true);
    expect(screen.text()).toBe('hello world');
  });

  it('turns predictions on once the median echo RTT reaches the threshold', () => {
    const { predictor: p, screen } = typeWithLatency('hello world', 60);

    expect(p.isShowing(10_000)).toBe(true);
    expect(p.medianRttMs()).toBe(60);
    // The final grid matches what the server echoed, never the predictions.
    expect(screen.text()).toBe('hello world');
  });

  it('keeps predictions on while the median stays above half the threshold', () => {
    // Hysteresis: once on, a 20 ms median (between the 15 ms off-point and the
    // 30 ms on-point) keeps predictions on. Only a median below 15 ms turns
    // them off, so a link hovering near the threshold does not flap.
    const p = predictor({ thresholdMs: 30 });
    let at = roundTrips(p, 60, 10, 0);
    expect(p.isShowing(at)).toBe(true);

    at = roundTrips(p, 20, 30, at); // the 24-sample window is now all 20 ms
    expect(p.medianRttMs()).toBe(20);
    expect(p.isShowing(at)).toBe(true);

    at = roundTrips(p, 10, 30, at); // now all 10 ms: below the 15 ms off-point
    expect(p.medianRttMs()).toBe(10);
    expect(p.isShowing(at)).toBe(false);
  });

  it('draws a predicted character dim, before the server echo arrives', () => {
    const p = predictor({ thresholdMs: 0 }); // threshold 0: always show

    expect(p.input('a', 0, { col: 0, cols: COLS, atLineEnd: true })).toBe(`${DIM_ON}a${DIM_OFF}`);
  });

  it('rolls a mispredicted character back when the server output disagrees', () => {
    const p = predictor({ thresholdMs: 0 });
    const screen = new ScreenModel();
    screen.apply(p.input('x', 0, { col: 0, cols: COLS, atLineEnd: true }));
    expect(screen.text()).toBe('x');

    const { prefix, suffix } = p.output('y', 40, { col: screen.x, cols: COLS, atLineEnd: true });
    screen.apply(prefix + 'y' + suffix);

    expect(prefix).toBe('\x1b[1D\x1b[1X'); // back to the start of the prediction, erase it
    expect(suffix).toBe('');
    expect(screen.text()).toBe('y');
  });

  it('keeps the unconfirmed tail of a multi-character prediction on screen', () => {
    const p = predictor({ thresholdMs: 0 });
    const screen = new ScreenModel();
    screen.apply(p.input('ab', 0, { col: 0, cols: COLS, atLineEnd: true }));

    // The server echoes only the first character; the second is still in flight.
    const { prefix, suffix } = p.output('a', 40, { col: screen.x, cols: COLS, atLineEnd: true });
    screen.apply(prefix + 'a' + suffix);

    expect(suffix).toBe(`${DIM_ON}b${DIM_OFF}`);
    expect(screen.text()).toBe('ab');
  });

  it('expires a prediction the server never echoes and rolls it back', () => {
    const p = predictor({ thresholdMs: 0 });
    const screen = new ScreenModel();
    screen.apply(p.input('q', 0, { col: 0, cols: COLS, atLineEnd: true }));

    screen.apply(p.expire(5_000));

    expect(screen.text()).toBe('');
  });

  it('backs off after consecutive misses and resumes after the backoff', () => {
    const p = predictor({ thresholdMs: 0, missesBeforeBackoff: 3, backoffMs: 30_000 });
    const screen = new ScreenModel();

    // Three keystrokes the agent answers with a redraw instead of an echo.
    for (let i = 0; i < 3; i += 1) {
      screen.apply(p.input('z', i * 10, { col: screen.x, cols: COLS, atLineEnd: true }));
      const { prefix, suffix } = p.output('\x1b[2K', i * 10 + 20, {
        col: screen.x,
        cols: COLS,
        atLineEnd: true,
      });
      screen.apply(prefix + '\x1b[2K' + suffix);
    }

    expect(p.isShowing(100)).toBe(false);
    expect(p.input('w', 100, { col: 0, cols: COLS, atLineEnd: true })).toBe('');

    // The expiry timer clears the unechoed 'w' typed while suspended, so it is
    // not drawn again when predictions resume.
    expect(p.expire(31_000)).toBe('');
    expect(p.isShowing(31_000)).toBe(true);
    expect(p.input('w', 31_000, { col: 0, cols: COLS, atLineEnd: true })).toBe(
      `${DIM_ON}w${DIM_OFF}`,
    );
  });

  it('never predicts on the alternate screen', () => {
    const p = predictor({ thresholdMs: 0 });
    p.output('\x1b[?1049h', 0, { col: 0, cols: COLS, atLineEnd: true });

    expect(p.input('a', 1, { col: 0, cols: COLS, atLineEnd: true })).toBe('');
    p.output('\x1b[?1049l', 2, { col: 0, cols: COLS, atLineEnd: true });
    expect(p.input('a', 3, { col: 0, cols: COLS, atLineEnd: true })).toBe(`${DIM_ON}a${DIM_OFF}`);
  });

  it('predicts nothing when disabled, as in read-only, recorded or ended views', () => {
    const p = predictor({ enabled: false, thresholdMs: 0 });

    expect(p.input('a', 0, { col: 0, cols: COLS, atLineEnd: true })).toBe('');
    expect(p.isShowing(0)).toBe(false);
  });

  it('never predicts past the last column', () => {
    const p = predictor({ thresholdMs: 0 });

    expect(p.input('a', 0, { col: COLS - 1, cols: COLS, atLineEnd: true })).toBe('');
  });

  it('removes displayed predictions when a non-printable key is typed', () => {
    const p = predictor({ thresholdMs: 0 });
    const screen = new ScreenModel();
    screen.apply(p.input('ab', 0, { col: 0, cols: COLS, atLineEnd: true }));

    // Enter moves the line somewhere the predictor cannot know, so it removes
    // its own text rather than leaving it where the shell may repaint.
    screen.apply(p.input('\r', 5, { col: screen.x, cols: COLS, atLineEnd: true }));

    expect(screen.text()).toBe('');
  });

  it('keeps the grid equal to the server echo for every injected latency', () => {
    // Injected-latency harness: the grid the user sees never differs from the
    // server's output, whatever the echo delay.
    for (const latencyMs of [0, 20, 30, 50, 120, 400]) {
      const { screen } = typeWithLatency('ls -la /tmp', latencyMs, {
        overrides: { thresholdMs: 30 },
      });
      expect(screen.text(), `latency ${latencyMs} ms`).toBe('ls -la /tmp');
    }
  });

  it('writes predicted glyphs at keystroke time once the link is measured slow', () => {
    // 120 ms echo: the first six echoes (t = 120..170 ms) establish the RTT,
    // so from about the 17th keystroke on, each keystroke is written dim
    // before its own echo can arrive.
    const { localWrites } = typeWithLatency('abcdefghijklmnopqrstuvwxyz', 120);

    const predicted = localWrites.slice(20);
    expect(predicted.length).toBeGreaterThan(0);
    for (const write of predicted) {
      expect(write.startsWith(DIM_ON)).toBe(true);
    }
  });

  it('measures and enables on a link whose echo takes longer than the expiry floor', () => {
    // Regression (review): an 800 ms echo must still be measured, so that the
    // predictor can turn on. Expiry must not pre-empt the late echo.
    const p = predictor();
    for (let k = 0; k < 10; k += 1) {
      const t = k * 2000;
      p.input('k', t, { col: 0, cols: COLS, atLineEnd: true });
      p.expire(t + 501); // the expiry timer fires while the 800 ms echo is still in flight
      p.output('k', t + 800, { col: 0, cols: COLS, atLineEnd: true });
    }

    expect(p.medianRttMs()).toBe(800);
    expect(p.isShowing(30_000)).toBe(true);
  });

  it('never predicts mid-line, where a server insert would corrupt the rollback', () => {
    // Regression (review): the cursor is inside existing text. Drawing there and
    // rolling back with ECH erases text the server's insert then cannot restore.
    const p = predictor({ thresholdMs: 0 });
    const screen = new ScreenModel();
    screen.apply('abc');

    expect(p.input('x', 0, { col: 1, cols: COLS, atLineEnd: false })).toBe('');
  });

  it('does not count in-flight keystrokes behind a timeout as misses', () => {
    // Regression (review): only the entry that timed out is a miss. Two
    // in-flight keystrokes must not add to the count that triggers backoff.
    const p = predictor({ thresholdMs: 0, missesBeforeBackoff: 2 });
    p.input('a', 0, { col: 0, cols: COLS, atLineEnd: true });
    p.input('b', 1900, { col: 0, cols: COLS, atLineEnd: true });
    p.input('c', 1950, { col: 0, cols: COLS, atLineEnd: true });

    p.expire(2100); // only 'a' (2100 ms old) has timed out

    expect(p.isShowing(2200)).toBe(true);
    expect(p.input('d', 2200, { col: 0, cols: COLS, atLineEnd: true })).toBe(
      `${DIM_ON}d${DIM_OFF}`,
    );
  });

  it('enters the alternate screen when the DECSET sequence is split across chunks', () => {
    // Regression (review): the sequence arrives as '\x1b[?104' then '9h'.
    const p = predictor({ thresholdMs: 0 });
    p.output('\x1b[?104', 0, { col: 0, cols: COLS, atLineEnd: true });
    p.output('9h', 1, { col: 0, cols: COLS, atLineEnd: true });

    expect(p.input('a', 2, { col: 0, cols: COLS, atLineEnd: true })).toBe('');
  });

  it('finds the alternate-screen parameter among several in one DECSET', () => {
    // Regression (review): `CSI ? 25 ; 1049 h` also switches the alternate screen.
    const p = predictor({ thresholdMs: 0 });
    p.output('\x1b[?25;1049h', 0, { col: 0, cols: COLS, atLineEnd: true });

    expect(p.input('a', 1, { col: 0, cols: COLS, atLineEnd: true })).toBe('');
  });

  it('turns off below half the threshold even while accuracy is low', () => {
    // Regression (review): a fast link must stop predicting. Turning off must not
    // wait for accuracy, because only turning on requires it.
    const p = predictor({ thresholdMs: 30, missesBeforeBackoff: 1000 });
    let at = roundTrips(p, 100, 6, 0);
    expect(p.isShowing(at)).toBe(true);

    // 21 misses (expired after the floor), then 3 fast confirmed echoes.
    for (let i = 0; i < 21; i += 1) {
      p.input('m', at, { col: 0, cols: COLS, atLineEnd: true });
      at += 2100;
      p.expire(at);
    }
    at = roundTrips(p, 5, 3, at);

    expect(p.isShowing(at)).toBe(false);
    expect(p.input('z', at, { col: 0, cols: COLS, atLineEnd: true })).toBe('');
  });

  it.todo('real Claude Code and Codex output fixtures: see milestone M3');
});
