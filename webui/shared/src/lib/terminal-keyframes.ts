/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The terminal at a moment, for the activity strip's scrub of the TUI view
 * (specs/WebUI-Task-Details-Page.md, TDP-AREQ7): the nearest keyframe before
 * the moment (a screen snapshot, every 2 s or 64 KB of output) and the PTY
 * output after it, never a replay from the start.
 *
 * The server answers `GET /api/v1/sessions/{id}/recording/keyframes?at=&have=`
 * from the recording's keyframe index, built once (crates/ah-recorder/src/
 * keyframes.rs). The client keeps the screens it has seen and says so
 * (`have`), so a scrub back and forth fetches only the output. The Storybook
 * stand-in answers the same from the recording's `keyframes.json`, built when
 * it was recorded ({@link keyframesFromFrames}).
 */

/** One keyframe: the screen before the PTY byte `byteOff`. */
export interface TerminalKeyframe {
  index: number;
  tMs: number;
  byteOff: number;
  cols: number;
  rows: number;
  /** The bytes that repaint the screen on a reset terminal (absent when the client has it). */
  screen?: string;
}

export type TerminalOutput =
  | { kind: 'data'; tMs: number; byteOff: number; dataBase64: string }
  | { kind: 'resize'; tMs: number; cols: number; rows: number };

/** `GET …/recording/keyframes` (the server's `RecordingKeyframesResponse`). */
export interface KeyframesResponse {
  sessionId: string;
  intervalMs: number;
  intervalBytes: number;
  count: number;
  /** Every keyframe's time, in order. */
  timesMs: number[];
  keyframe?: TerminalKeyframe;
  output: TerminalOutput[];
}

/** Asks for the terminal at `atMs` (or, without it, the index alone). */
export type FetchKeyframes = (
  atMs: number | undefined,
  have: number[],
) => Promise<KeyframesResponse>;

/** The terminal at a moment, ready to write into a terminal emulator. */
export interface TerminalAtMoment {
  atMs: number;
  keyframe: TerminalKeyframe;
  /** The keyframe's screen. */
  screen: string;
  output: TerminalOutput[];
}

/**
 * The moment that asks for the terminal's latest state: past any recording's
 * end (the server saturates it), so the answer is the last keyframe and all
 * the output after it.
 */
export const LATEST_MOMENT_MS = Number.MAX_SAFE_INTEGER;

/** How many bytes a base64 string decodes to. */
function base64Length(data: string): number {
  const padding = data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0;
  return Math.max(0, Math.floor((data.length * 3) / 4) - padding);
}

/**
 * The PTY byte offset a moment's screen stands at: the end of its last
 * output, or the keyframe's own offset when nothing followed it. A terminal
 * fed the PTY stream from the start shows the same screen once it has written
 * this many bytes.
 */
export function momentEndOffset(moment: Pick<TerminalAtMoment, 'keyframe' | 'output'>): number {
  let end = moment.keyframe.byteOff;
  for (const output of moment.output) {
    if (output.kind === 'data')
      end = Math.max(end, output.byteOff + base64Length(output.dataBase64));
  }
  return end;
}

/** `fetch` against the REST server: `GET {base}/sessions/{id}/recording/keyframes`. */
export function restKeyframes(
  baseUrl: string,
  sessionId: string,
  fetchFn: typeof fetch = (...args) => fetch(...args),
): FetchKeyframes {
  const base = baseUrl.replace(/\/$/, '');
  return restKeyframesAt(
    `${base}/sessions/${encodeURIComponent(sessionId)}/recording/keyframes`,
    fetchFn,
  );
}

/**
 * The keyframes route of a session from its `/events` URL: the same base,
 * session path and query (the active team's scoping, `?team=…`), so the
 * request reaches the session the events stream does.
 */
export function keyframesUrlFromEventsUrl(eventsUrl: string): string {
  return eventsUrl.replace(/\/events(?=$|[?#])/, '/recording/keyframes');
}

/** `fetch` against a keyframes route URL, which may carry a query of its own. */
export function restKeyframesAt(
  url: string,
  fetchFn: typeof fetch = (...args) => fetch(...args),
): FetchKeyframes {
  const hashAt = url.indexOf('#');
  const endpoint = hashAt >= 0 ? url.slice(0, hashAt) : url;
  return async (atMs, have) => {
    const query = new URLSearchParams();
    if (atMs !== undefined) query.set('at', String(Math.round(atMs)));
    if (have.length) query.set('have', have.join(','));
    const params = query.toString();
    const separator = endpoint.includes('?') ? '&' : '?';
    const response = await fetchFn(params ? `${endpoint}${separator}${params}` : endpoint);
    if (!response.ok) throw new Error(`recording/keyframes: ${response.status}`);
    return (await response.json()) as KeyframesResponse;
  };
}

/**
 * A client of one recording's keyframes that keeps the screens it has seen:
 * the first request reads the index of times; later ones name the keyframe
 * they hold, so only the output after it travels.
 */
export function createKeyframeClient(fetchKeyframes: FetchKeyframes) {
  const screens = new Map<number, string>();
  let times: number[] | undefined;
  const nearest = (atMs: number): number | undefined => {
    if (!times?.length) return undefined;
    let lo = 0;
    let hi = times.length - 1;
    if (times[0]! > atMs) return 0;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (times[mid]! <= atMs) lo = mid;
      else hi = mid - 1;
    }
    return lo;
  };
  return {
    /** The terminal at `atMs`; undefined when the recording has no output. */
    async at(atMs: number): Promise<TerminalAtMoment | undefined> {
      const index = nearest(atMs);
      const have = index !== undefined && screens.has(index) ? [index] : [];
      const response = await fetchKeyframes(atMs, have);
      times = response.timesMs;
      const keyframe = response.keyframe;
      if (!keyframe) return undefined;
      if (keyframe.screen !== undefined) screens.set(keyframe.index, keyframe.screen);
      const screen = keyframe.screen ?? screens.get(keyframe.index) ?? '';
      return { atMs, keyframe, screen, output: response.output };
    },
    /** How many screens are cached. */
    cached: () => screens.size,
  };
}

/** A recording's keyframes as the recorder wrote them (`keyframes.json`). */
export interface RecordedKeyframes {
  intervalMs: number;
  intervalBytes: number;
  keyframes: Required<TerminalKeyframe>[];
}

/** The recorded PTY frames the TUI view replays (`pty-sse.json`). */
export type RecordedFrame =
  | { type: 'terminal'; encoding: 'base64'; data: string; timestamp: number }
  | { type: 'terminal_resize'; cols: number; rows: number; timestamp: number };

function base64Bytes(data: string): Uint8Array {
  return Uint8Array.from(atob(data), c => c.charCodeAt(0));
}

function bytesBase64(bytes: Uint8Array): string {
  let text = '';
  for (let i = 0; i < bytes.length; i += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(text);
}

/**
 * The server's keyframes route over a recording's frames and its recorded
 * keyframes (the stand-in): the byte offsets count the frames' decoded bytes
 * in order, as the keyframes' builder counted them. The offsets are computed
 * once, when the stand-in is made; each request is a binary search and a slice.
 */
export function keyframesFromFrames(
  sessionId: string,
  frames: readonly RecordedFrame[],
  recorded: RecordedKeyframes,
): FetchKeyframes {
  const offsets: number[] = [];
  let off = 0;
  for (const frame of frames) {
    offsets.push(off);
    if (frame.type === 'terminal') off += base64Bytes(frame.data).length;
  }
  const times = recorded.keyframes.map(keyframe => keyframe.tMs);
  return async (atMs, have) => {
    const response: KeyframesResponse = {
      sessionId,
      intervalMs: recorded.intervalMs,
      intervalBytes: recorded.intervalBytes,
      count: recorded.keyframes.length,
      timesMs: times,
      output: [],
    };
    if (atMs === undefined || recorded.keyframes.length === 0) return response;
    let k = 0;
    for (let lo = 0, hi = times.length - 1; lo <= hi; ) {
      const mid = (lo + hi) >> 1;
      if (times[mid]! <= atMs) {
        k = mid;
        lo = mid + 1;
      } else hi = mid - 1;
    }
    const keyframe = recorded.keyframes[k]!;
    // The first frame that ends after the keyframe's byte.
    let first = frames.length;
    for (let lo = 0, hi = frames.length - 1; lo <= hi; ) {
      const mid = (lo + hi) >> 1;
      const frame = frames[mid]!;
      const end = offsets[mid]! + (frame.type === 'terminal' ? base64Bytes(frame.data).length : 0);
      if (end > keyframe.byteOff || frame.timestamp >= keyframe.tMs) {
        first = mid;
        hi = mid - 1;
      } else lo = mid + 1;
    }
    for (let i = first; i < frames.length; i++) {
      const frame = frames[i]!;
      if (frame.timestamp > atMs) break;
      if (frame.type === 'terminal_resize') {
        if (frame.timestamp >= keyframe.tMs)
          response.output.push({
            kind: 'resize',
            tMs: frame.timestamp,
            cols: frame.cols,
            rows: frame.rows,
          });
        continue;
      }
      const bytes = base64Bytes(frame.data);
      const skip = Math.max(0, keyframe.byteOff - offsets[i]!);
      if (skip >= bytes.length) continue;
      response.output.push({
        kind: 'data',
        tMs: frame.timestamp,
        byteOff: offsets[i]! + skip,
        dataBase64: skip ? bytesBase64(bytes.subarray(skip)) : frame.data,
      });
    }
    response.keyframe = have.includes(keyframe.index)
      ? {
          index: keyframe.index,
          tMs: keyframe.tMs,
          byteOff: keyframe.byteOff,
          cols: keyframe.cols,
          rows: keyframe.rows,
        }
      : keyframe;
    return response;
  };
}
