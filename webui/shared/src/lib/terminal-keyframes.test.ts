/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * TDP-AREQ7: the terminal at a moment from its nearest keyframe and the
 * output after it (the stand-in's route over a recording's frames), and the
 * client's cache of the screens it has seen.
 */

import { describe, expect, it, vi } from 'vitest';

import {
  createKeyframeClient,
  keyframesFromFrames,
  type RecordedFrame,
  type RecordedKeyframes,
  keyframesUrlFromEventsUrl,
  restKeyframesAt,
} from './terminal-keyframes.js';

const frames: RecordedFrame[] = [
  { type: 'terminal_resize', cols: 80, rows: 24, timestamp: 1000 },
  { type: 'terminal', encoding: 'base64', data: btoa('one\r\n'), timestamp: 1000 },
  { type: 'terminal', encoding: 'base64', data: btoa('two\r\n'), timestamp: 2000 },
  { type: 'terminal', encoding: 'base64', data: btoa('three\r\n'), timestamp: 3000 },
  { type: 'terminal', encoding: 'base64', data: btoa('four\r\n'), timestamp: 4000 },
];
const keyframes: RecordedKeyframes = {
  intervalMs: 2000,
  intervalBytes: 65536,
  keyframes: [
    { index: 0, tMs: 1000, byteOff: 0, cols: 80, rows: 24, screen: '\x1bc' },
    { index: 1, tMs: 3000, byteOff: 10, cols: 80, rows: 24, screen: '\x1bcone\r\ntwo\r\n' },
  ],
};

describe('tdp_areq7 terminal keyframes', () => {
  it('answers the nearest keyframe before the moment and the output after it', async () => {
    const route = keyframesFromFrames('s', frames, keyframes);
    const at = await route(3500, []);
    expect(at.keyframe).toMatchObject({ index: 1, screen: '\x1bcone\r\ntwo\r\n' });
    expect(at.output.map(o => (o.kind === 'data' ? atob(o.dataBase64) : o.kind))).toEqual([
      'three\r\n',
    ]);
    const end = await route(9000, [1]);
    expect(end.keyframe?.screen).toBeUndefined();
    expect(end.output).toHaveLength(2);
    const start = await route(1500, []);
    expect(start.keyframe?.index).toBe(0);
    expect(start.output.map(o => o.kind)).toEqual(['resize', 'data']);
  });

  it('the client asks for a screen once and then only for the output', async () => {
    const route = vi.fn(keyframesFromFrames('s', frames, keyframes));
    const client = createKeyframeClient(route);
    const first = await client.at(3200);
    expect(first?.screen).toBe('\x1bcone\r\ntwo\r\n');
    const again = await client.at(3900);
    expect(route.mock.calls[1]![1]).toEqual([1]);
    expect(again?.screen).toBe('\x1bcone\r\ntwo\r\n');
    expect(client.cached()).toBe(1);
  });
});

describe('tdp_areq7 the keyframes route keeps the session URL', () => {
  it("carries the events URL's base and team scoping", async () => {
    const url = keyframesUrlFromEventsUrl('/api/v1/sessions/s%2F1/events?team=acme');
    expect(url).toBe('/api/v1/sessions/s%2F1/recording/keyframes?team=acme');
    const fetchFn = vi.fn(
      async () =>
        new Response(
          JSON.stringify({
            sessionId: 's',
            intervalMs: 2000,
            intervalBytes: 1,
            count: 0,
            timesMs: [],
            output: [],
          }),
        ),
    );
    await restKeyframesAt(url, fetchFn as unknown as typeof fetch)(1500.4, [2, 3]);
    expect(fetchFn).toHaveBeenCalledWith(
      '/api/v1/sessions/s%2F1/recording/keyframes?team=acme&at=1500&have=2%2C3',
    );
    await restKeyframesAt(
      '/api/v1/sessions/s/recording/keyframes',
      fetchFn as unknown as typeof fetch,
    )(undefined, []);
    expect(fetchFn).toHaveBeenLastCalledWith('/api/v1/sessions/s/recording/keyframes');
  });
});
