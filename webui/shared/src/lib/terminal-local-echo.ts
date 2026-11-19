// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only
//
// Predictive local echo for the WebUI live terminal (spec: WebUI-PRD.md,
// "Live Terminal: Predictive Local Echo", LECHO-AREQ1..LECHO-AREQ7).
//
// Design derived from VS Code's terminal typeahead, which is MIT-licensed:
//   Copyright (c) Microsoft Corporation. All rights reserved.
//   Licensed under the MIT License.
//   Source: src/vs/workbench/contrib/terminalContrib/typeAhead/browser/
//           terminalTypeAheadAddon.ts (microsoft/vscode, main).
// The model is the same: predict printable keystrokes, show them dim only while
// the measured echo latency is high, confirm them against the server's bytes,
// roll back on disagreement, and back off when predictions keep missing. The
// code is rewritten for this panel and does not depend on xterm.js internals.
//
// Mosh's prediction engine (GPL-3.0) was studied as a design reference only;
// none of its code is used here.
//
// This module is pure: it holds no DOM or xterm handle. The caller owns the
// terminal, passes the cursor column it sees, and writes exactly the strings
// the predictor returns. Every server chunk must go through `output` before it
// is written, so the server's bytes are always the record of the screen.

/** Dim style on, as SGR 2 (faint). LECHO-AREQ5. */
const DIM_ON = '\x1b[2m';
/** Normal intensity, as SGR 22. */
const DIM_OFF = '\x1b[22m';

/** Longest keystroke batch predicted; a paste is never predicted. */
const MAX_PREDICTED_BATCH = 8;

/** Ring buffer of recent prediction outcomes, as in VS Code's PredictionStats. */
const STATS_WINDOW = 24;

/** More than this many samples are needed before latency can turn predictions on. */
const MIN_SAMPLES_TO_TURN_ON = 5;

/** Accuracy above this is needed before latency can turn predictions on. */
const MIN_ACCURACY_TO_TURN_ON = 0.3;

/** Predictions turn off only below this fraction of the threshold (hysteresis). */
const TOGGLE_OFF_FRACTION = 0.5;

/**
 * An unechoed prediction older than this is expired, and counts as a miss. The
 * floor is 2 s, not VS Code's 500 ms: a link whose echo takes longer than the
 * floor would otherwise never confirm a prediction, so it could never turn on.
 */
const MIN_EXPIRY_MS = 2000;

/** DECSET/DECRST: `?47`, `?1047` and `?1049` switch the alternate screen. */
// eslint-disable-next-line no-control-regex -- the sequence this matches starts with ESC
const ALT_SCREEN_RE = /\x1b\[\?([0-9;]*)([hl])/g;
const ALT_SCREEN_PARAMS = new Set(['47', '1047', '1049']);
/** Enough of the previous chunk to finish a sequence split across two chunks. */
const ALT_SCREEN_TAIL_LENGTH = 32;

export interface LocalEchoOptions {
  /** False: never predict. Read-only, recorded and ended views pass false. */
  enabled: boolean;
  /**
   * Median echo round trip, in ms, at or above which predictions are shown.
   * 0 always shows, a negative value never does. Default 30 (VS Code's
   * `localEchoLatencyThreshold`).
   */
  thresholdMs?: number;
  /** Consecutive missed predictions that suspend the feature. Default 3. */
  missesBeforeBackoff?: number;
  /** How long predictions stay suspended after a backoff. Default 30 s. */
  backoffMs?: number;
}

/** Where the caller's terminal cursor is, as it shows on screen right now. */
export interface LocalEchoCursor {
  /** 0-based column, including any predictions already drawn. */
  col: number;
  cols: number;
  /**
   * True when the cursor is at the end of the line's text, with nothing after
   * it. Predicting mid-line is never safe: a server insert or delete moves the
   * text that the rollback would erase. The caller knows the buffer and sets this.
   */
  atLineEnd: boolean;
}

/** What to write around a server chunk: `prefix + chunk + suffix`, in one write. */
export interface LocalEchoServerWrite {
  prefix: string;
  suffix: string;
}

interface PendingChar {
  char: string;
  sentAt: number;
}

interface Outcome {
  /** Round trip in ms, or undefined when the prediction was missed. */
  latencyMs: number | undefined;
  correct: boolean;
}

/** `CSI n D` then `CSI n X`: move back over `n` drawn cells and erase them. */
function rollbackFor(n: number): string {
  return n > 0 ? `\x1b[${n}D\x1b[${n}X` : '';
}

function isPredictable(data: string): boolean {
  return /^[\x20-\x7e]+$/.test(data);
}

export class LocalEchoPredictor {
  private enabled: boolean;
  private readonly thresholdMs: number;
  private readonly missesBeforeBackoff: number;
  private readonly backoffMs: number;

  /** Unconfirmed characters, in order; they start at the real cursor. */
  private pending: PendingChar[] = [];
  /** True when every pending character is currently drawn dim on screen. */
  private shown = false;
  private readonly outcomes: Outcome[] = [];
  private outcomeIndex = 0;
  private on = false;
  private consecutiveMisses = 0;
  private suspendedUntil: number | undefined;
  private altScreen = false;
  /** Tail of the output seen so far, to catch a sequence split across chunks. */
  private altTail = '';

  constructor(options: LocalEchoOptions) {
    this.enabled = options.enabled;
    this.thresholdMs = options.thresholdMs ?? 30;
    this.missesBeforeBackoff = options.missesBeforeBackoff ?? 3;
    this.backoffMs = options.backoffMs ?? 30_000;
  }

  /**
   * The user typed `data` at `now`. Returns what to write to the local screen
   * before the keystroke goes to the server. Predictions are never sent to the
   * server; only the keystroke is.
   */
  input(data: string, now: number, cursor: LocalEchoCursor): string {
    if (
      !this.enabled ||
      this.altScreen ||
      !cursor.atLineEnd ||
      !isPredictable(data) ||
      data.length > MAX_PREDICTED_BATCH
    ) {
      return this.drop();
    }
    const realCol = cursor.col - (this.shown ? this.pending.length : 0);
    if (realCol + this.pending.length + data.length >= cursor.cols) {
      // Predictions must never wrap; the shell draws that part itself.
      return this.drop();
    }

    let out = '';
    const showing = this.isShowing(now);
    if (this.shown && !showing) {
      out += rollbackFor(this.pending.length);
      this.shown = false;
    }
    for (const char of data) this.pending.push({ char, sentAt: now });

    if (showing) {
      // Turning on draws the whole unconfirmed queue at the real cursor, so a
      // fast typist behind a slow link sees predictions straight away.
      const drawn = this.shown ? data : this.pending.map(p => p.char).join('');
      out += DIM_ON + drawn + DIM_OFF;
      this.shown = true;
    }
    return out;
  }

  /**
   * The server sent `chunk` at `now`. Returns the strings to wrap around it.
   * The caller must write `prefix + chunk + suffix` in one write.
   */
  output(chunk: string, now: number, cursor: LocalEchoCursor): LocalEchoServerWrite {
    const altBefore = this.altScreen;
    this.scanAltScreen(chunk);
    if (this.altScreen !== altBefore && this.altScreen) {
      // Entering the alternate screen: the program owns the screen now.
      return { prefix: this.drop(), suffix: '' };
    }

    // Where the real cursor sits before the rollback: the start of the drawn run.
    const realCol = cursor.col - (this.shown ? this.pending.length : 0);
    const prefix = this.shown ? rollbackFor(this.pending.length) : '';
    this.shown = false;

    let i = 0;
    let mismatched = false;
    while (i < chunk.length) {
      const next = this.pending[0];
      if (next === undefined) break;
      if (chunk[i] !== next.char) {
        // The server drew something other than the prediction: the agent's
        // own redraw, a different byte, or a control sequence. Every
        // outstanding prediction is missed, and the queue is discarded.
        this.recordMisses(this.pending.length, now);
        this.pending = [];
        mismatched = true;
        break;
      }
      this.recordOutcome(now - next.sentAt, true, now);
      this.pending.shift();
      i += 1;
    }

    let suffix = '';
    const showing = this.isShowing(now);
    if (
      !mismatched &&
      showing &&
      this.pending.length > 0 &&
      i === chunk.length &&
      isPredictable(chunk) &&
      realCol + chunk.length + this.pending.length < cursor.cols
    ) {
      // The echo confirmed a prefix and the rest is still in flight. Draw the
      // rest again after the echoed text, where the cursor now is.
      suffix = DIM_ON + this.pending.map(p => p.char).join('') + DIM_OFF;
      this.shown = true;
    }
    return { prefix, suffix };
  }

  /**
   * Called on a timer. Expires predictions the server never echoed, rolls them
   * back, and returns the text to write.
   */
  expire(now: number): string {
    const oldest = this.pending[0];
    if (oldest === undefined) return '';
    const expiry = this.expiryMs();
    if (now - oldest.sentAt <= expiry) return '';
    const out = this.shown ? rollbackFor(this.pending.length) : '';
    // Only the entries that timed out are misses. A keystroke still in flight
    // behind them is discarded uncounted, so it cannot trip the backoff.
    const timedOut = this.pending.filter(p => now - p.sentAt > expiry).length;
    this.recordMisses(timedOut, now);
    this.pending = [];
    this.shown = false;
    return out;
  }

  /**
   * Turns the feature on or off (the per-viewer toggle, or a read-only change).
   * Returns the text to write: any drawn predictions are rolled back at once.
   */
  setEnabled(enabled: boolean): string {
    this.enabled = enabled;
    return enabled ? '' : this.drop();
  }

  /** Forgets all state, e.g. after a resize. Returns the text to write. */
  reset(): string {
    return this.drop();
  }

  /**
   * Notes server text that is painted without being reconciled with predictions
   * (a screen snapshot). It tracks the alternate screen only, so a panel that
   * attaches to a full-screen program does not predict on it.
   */
  observeRepaint(text: string): void {
    this.scanAltScreen(text);
  }

  /** Whether predictions would be shown at `now`. */
  isShowing(now: number): boolean {
    if (!this.enabled || this.altScreen) return false;
    if (this.suspendedUntil !== undefined && now < this.suspendedUntil) return false;
    if (this.thresholdMs < 0) return false;
    if (this.thresholdMs === 0) return true;

    const correct = this.outcomes.filter(o => o.correct).length;
    const accuracy = correct / (this.outcomes.length || 1);
    const median = this.medianRttMs();
    if (this.outcomes.length > MIN_SAMPLES_TO_TURN_ON && median !== undefined) {
      // Turning on also needs accuracy; turning off does not. A fast link must
      // stop predicting even when its recent predictions have been missing.
      if (median >= this.thresholdMs && accuracy > MIN_ACCURACY_TO_TURN_ON) {
        this.on = true;
      } else if (median < this.thresholdMs * TOGGLE_OFF_FRACTION) {
        this.on = false;
      }
    }
    return this.on;
  }

  /** Median round trip of confirmed predictions in the window, or undefined. */
  medianRttMs(): number | undefined {
    const latencies = this.outcomes
      .filter(o => o.correct && o.latencyMs !== undefined)
      .map(o => o.latencyMs as number)
      .sort((a, b) => a - b);
    if (latencies.length === 0) return undefined;
    // The upper median for an even count, as VS Code's PredictionStats does.
    return latencies[Math.floor(latencies.length / 2)];
  }

  /** Rolls back whatever is drawn, forgets the pending queue, and returns the rollback. */
  private drop(): string {
    const out = this.shown ? rollbackFor(this.pending.length) : '';
    this.pending = [];
    this.shown = false;
    return out;
  }

  /** Expiry is at least 500 ms, or 1.5x the slowest confirmed round trip. */
  private expiryMs(): number {
    let slowest = 0;
    for (const o of this.outcomes) {
      if (o.correct && o.latencyMs !== undefined) slowest = Math.max(slowest, o.latencyMs);
    }
    return Math.max(MIN_EXPIRY_MS, slowest * 1.5);
  }

  private recordOutcome(latencyMs: number | undefined, correct: boolean, now: number): void {
    this.outcomes[this.outcomeIndex] = { latencyMs, correct };
    this.outcomeIndex = (this.outcomeIndex + 1) % STATS_WINDOW;

    if (correct) {
      this.consecutiveMisses = 0;
      return;
    }
    this.consecutiveMisses += 1;
    if (this.consecutiveMisses >= this.missesBeforeBackoff) {
      // Agent TUIs that redraw their own input box miss every prediction. Stop
      // predicting for a while, rather than flicker a wrong glyph on every key.
      this.suspendedUntil = now + this.backoffMs;
      this.consecutiveMisses = 0;
    }
  }

  /**
   * Looks for alternate-screen toggles in `chunk`, including a sequence split
   * across the previous chunk, and keeps the state of the last one seen.
   */
  private scanAltScreen(chunk: string): void {
    const text = this.altTail + chunk;
    for (const [, params = '', final = ''] of text.matchAll(ALT_SCREEN_RE)) {
      if (params.split(';').some(param => ALT_SCREEN_PARAMS.has(param))) {
        this.altScreen = final === 'h';
      }
    }
    this.altTail = text.slice(-ALT_SCREEN_TAIL_LENGTH);
  }

  private recordMisses(count: number, now: number): void {
    for (let i = 0; i < count; i += 1) this.recordOutcome(undefined, false, now);
  }
}
