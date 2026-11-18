/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Unit tests of how the in-page audio tap (../audio-tap.ts) dates what it
 * records: the page-side script runs unchanged in a Node `vm` context, and
 * the test posts its recorder messages with chosen context frames and
 * arrival times.
 *
 * Stand-in (justified): the browser's Web Audio objects are minimal fakes
 * (an AudioContext, AudioNode, AudioWorkletNode whose port the test posts
 * to, MediaDevices returning one fake track). The defect these tests pin
 * down is in how the tap turns the worklet's frame numbers and the messages'
 * arrival times into wall-clock windows, and a real Chromium cannot be made
 * to produce a given frame sequence on demand: the first message's
 * misreported frame showed up only under load on m4. The end-to-end tests in
 * browser-voice-backend.test.ts run the same script in Chromium.
 */

import { test, expect } from '@playwright/test';
import { createContext, runInContext } from 'vm';
import {
  AUDIO_TAP_GLOBAL,
  audioTapInitScript,
  firstAudibleWindow,
  windowTime,
  type TapSnapshot,
} from '../audio-tap.js';

const RATE = 48_000;
const BATCH = 1280;

/** A page with the tap installed, whose recorder messages the test posts. */
function tapPage(): {
  /** Set the page clock (epoch ms) for what happens next. */
  at(ms: number): void;
  /** Open the microphone and wait for the recorder to exist. */
  openMicrophone(): Promise<void>;
  /** Post one input-recorder message (frame, samples) arriving at the current clock. */
  post(frame: number, samples: Float32Array): void;
  snapshot(): TapSnapshot;
} {
  let clock = 1_000_000;
  const workletNodes: Array<{ port: { onmessage?: (ev: { data: unknown }) => void } }> = [];
  class AudioNode {
    context: unknown;
    channelCount = 2;
    channelCountMode = 'max';
    channelInterpretation = 'speakers';
    gain = { value: 1 };
    constructor(context?: unknown) {
      this.context = context;
    }
    connect(): void {}
    disconnect(): void {}
  }
  class AudioDestinationNode extends AudioNode {}
  class AudioWorkletNode extends AudioNode {
    port: { onmessage?: (ev: { data: unknown }) => void } = {};
    constructor(context: unknown) {
      super(context);
      workletNodes.push(this);
    }
  }
  class AudioContext {
    sampleRate = RATE;
    destination = new AudioDestinationNode(this);
    audioWorklet = { addModule: () => Promise.resolve() };
    createGain() {
      return new AudioNode(this);
    }
    createMediaStreamSource() {
      return new AudioNode(this);
    }
    createMediaStreamDestination() {
      return Object.assign(new AudioNode(this), { stream: new MediaStream() });
    }
    resume() {
      return Promise.resolve();
    }
  }
  class OfflineAudioContext {
    readonly offline = true;
  }
  class MediaStream {
    getAudioTracks() {
      return [];
    }
  }
  const track = { label: 'Fake Default Audio Input', getSettings: () => ({ deviceId: 'fake' }) };
  class MediaDevices {
    getUserMedia() {
      return Promise.resolve({ getAudioTracks: () => [track] });
    }
    enumerateDevices() {
      return Promise.resolve([]);
    }
  }
  class HTMLMediaElement {
    play() {
      return Promise.resolve();
    }
  }
  const sandbox: Record<string, unknown> = {
    performance: { timeOrigin: 0, now: () => clock },
    AudioContext,
    AudioNode,
    AudioDestinationNode,
    AudioWorkletNode,
    OfflineAudioContext,
    MediaStream,
    MediaDevices,
    HTMLMediaElement,
    Blob: class {
      readonly blob = true;
    },
    URL: { createObjectURL: () => 'blob:tap' },
    WeakSet,
    WeakMap,
    Set,
    Int16Array,
    Float32Array,
    Uint8Array,
    Math,
    JSON,
    String,
    Promise,
    btoa: (s: string) => Buffer.from(s, 'binary').toString('base64'),
    document: { addEventListener: () => undefined },
  };
  sandbox.window = sandbox;
  const ctx = createContext(sandbox);
  runInContext(audioTapInitScript({ output: false }), ctx);
  const tap = sandbox[AUDIO_TAP_GLOBAL] as { snapshot(o?: unknown): TapSnapshot };
  return {
    at(ms) {
      clock = ms;
    },
    async openMicrophone() {
      await (new MediaDevices() as { getUserMedia(c: unknown): Promise<unknown> }).getUserMedia({
        audio: true,
      });
      // The tap's recorder is set up in promise callbacks.
      for (let i = 0; i < 10 && !workletNodes[0]?.port.onmessage; i++) await Promise.resolve();
      expect(workletNodes[0]?.port.onmessage).toBeDefined();
    },
    post(frame, samples) {
      workletNodes[0].port.onmessage!({ data: { frame, samples } });
    },
    snapshot() {
      return JSON.parse(JSON.stringify(tap.snapshot()));
    },
  };
}

/** One message's worth of silence, or of a loud tone. */
const silence = () => new Float32Array(BATCH);
const tone = () => new Float32Array(BATCH).fill(0.5);

/**
 * Post contiguous messages from `fromFrame` until `toFrame`, each arriving
 * 1 ms after its last frame (context frame 0 = epoch ms `t0`), loud from
 * `loudFrom` on.
 */
function stream(
  page: ReturnType<typeof tapPage>,
  t0: number,
  fromFrame: number,
  toFrame: number,
  loudFrom: number,
): void {
  for (let f = fromFrame; f < toFrame; f += BATCH) {
    page.at(t0 + ((f + BATCH) / RATE) * 1000 + 1);
    page.post(f, f >= loudFrom ? tone() : silence());
  }
}

test.describe('the audio tap dates its windows by the recorder frames', () => {
  test('a first message that reports frame 0 late is placed where the second starts', async () => {
    // As observed on m4 under load: the context started at t0, the worklet's
    // first message arrived 0.36 s later saying frame 0, and the second
    // started at frame 16896. The sound starts at frame 48000 (t0 + 1 s).
    const page = tapPage();
    const t0 = 1_000_000;
    page.at(t0);
    await page.openMicrophone();
    page.at(t0 + 361);
    page.post(0, silence());
    stream(page, t0, 16_896, 96_000, 48_000);
    const input = page.snapshot().input;
    const idx = firstAudibleWindow(input);
    expect(idx).toBeGreaterThanOrEqual(0);
    // Within one 20 ms window of the true time, not 0.33 s early.
    expect(Math.abs(windowTime(input, idx) - (t0 + 1000))).toBeLessThanOrEqual(20);
    expect(input.startedAt).toBeCloseTo(t0 + ((16_896 - BATCH) / RATE) * 1000, -1);
    expect(input.gaps).toBe(0);
  });

  test('frames the recorder missed are silence, so later windows keep their time', async () => {
    const page = tapPage();
    const t0 = 2_000_000;
    page.at(t0);
    await page.openMicrophone();
    stream(page, t0, 0, 12_800, Infinity);
    // 0.1 s (4800 frames) never reached the recorder, then the stream goes on.
    stream(page, t0, 12_800 + 4800, 96_000, 48_000);
    const input = page.snapshot().input;
    expect(input.gaps).toBe(1);
    const idx = firstAudibleWindow(input);
    expect(Math.abs(windowTime(input, idx) - (t0 + 1000))).toBeLessThanOrEqual(20);
  });

  test('overlapping frames are dropped, so later windows keep their time', async () => {
    const page = tapPage();
    const t0 = 3_000_000;
    page.at(t0);
    await page.openMicrophone();
    stream(page, t0, 0, 12_800, Infinity);
    // A message that repeats 256 frames already recorded.
    page.at(t0 + ((12_800 - 256 + BATCH) / RATE) * 1000 + 1);
    page.post(12_800 - 256, silence());
    stream(page, t0, 12_800 - 256 + BATCH, 96_000, 48_000);
    const input = page.snapshot().input;
    expect(input.gaps).toBe(1);
    const idx = firstAudibleWindow(input);
    expect(Math.abs(windowTime(input, idx) - (t0 + 1000))).toBeLessThanOrEqual(20);
  });

  test('a contiguous stream is dated from its first frame', async () => {
    const page = tapPage();
    const t0 = 4_000_000;
    page.at(t0);
    await page.openMicrophone();
    stream(page, t0, 0, 96_000, 48_000);
    const input = page.snapshot().input;
    expect(input.gaps).toBe(0);
    expect(input.startedAt).toBeCloseTo(t0 + 1, 0);
    const idx = firstAudibleWindow(input);
    expect(Math.abs(windowTime(input, idx) - (t0 + 1000))).toBeLessThanOrEqual(20);
  });
});
