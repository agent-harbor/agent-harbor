/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production services of an answered call (lib/voice/calls/answered.ts):
 * the call's event stream over `EventSource`, stopped at the call's end; the
 * hang-up through the REST client; the media socket's URL for this surface.
 *
 * Mocks, and why: `EventSource` and the WebSocket are browser objects jsdom
 * lacks, so both are fakes whose calls the test reads, and the media's
 * microphone and player are fakes because none may open in an automated run.
 * The REST client is a fake with the three methods used; what they send is
 * the REST client's own test (js-libs/rest-client/src/voice-rings.test.ts).
 */

import { createRoot } from 'solid-js';
import { describe, expect, it, vi } from 'vitest';

import { createApiAnsweredCallServices, type AnsweredCallApi } from '../answered';
import type { CallEvent } from '../call';
import type { CallMediaDeps, CallMediaSocket } from '../media';

class FakeEventSource {
  static instances: FakeEventSource[] = [];
  closed = false;
  readonly listeners = new Map<string, ((event: MessageEvent<string>) => void)[]>();
  constructor(readonly url: string) {
    FakeEventSource.instances.push(this);
  }
  addEventListener(name: string, listener: (event: MessageEvent<string>) => void) {
    this.listeners.set(name, [...(this.listeners.get(name) ?? []), listener]);
  }
  close() {
    this.closed = true;
  }
  send(name: string, data: string) {
    for (const listener of this.listeners.get(name) ?? []) {
      listener(new MessageEvent(name, { data }));
    }
  }
}

const api = (): AnsweredCallApi & {
  hangUpVoiceCall: ReturnType<typeof vi.fn>;
  answerVoiceCallVerdict: ReturnType<typeof vi.fn>;
} => ({
  voiceCallEventsUrl: id => `/api/v1/voice/calls/${id}/events`,
  voiceCallMediaUrl: (id, surface) => `/api/v1/voice/calls/${id}/media?surface=${surface}`,
  hangUpVoiceCall: vi.fn(async () => undefined),
  answerVoiceCallVerdict: vi.fn(async (_callId: string, n: number, action: string) => ({
    n,
    state: action === 'confirm' ? 'confirmed' : 'discarded',
  })),
});

const surface = { id: 'web-1', label: 'Firefox on Linux' };

describe('the answered call services', () => {
  it('follow the call, and stop at its end rather than reconnect', () => {
    FakeEventSource.instances = [];
    const services = createApiAnsweredCallServices(api(), surface, {
      EventSource: FakeEventSource as unknown as typeof EventSource,
    });
    const seen: CallEvent[] = [];
    services.call.subscribeCall('call-1', event => seen.push(event));
    const source = FakeEventSource.instances[0];
    expect(source?.url).toBe('/api/v1/voice/calls/call-1/events');
    source?.send('state', '{"state":"listening"}');
    source?.send('transcript', '{"bad":true}');
    source?.send('ended', '{"reason":"user_requested"}');
    expect(source?.closed).toBe(true);
    source?.send('state', '{"state":"speaking"}');
    expect(seen).toEqual([
      { event: 'state', state: 'listening' },
      { event: 'ended', reason: 'user_requested' },
    ]);
  });

  it('hang up through the REST client', async () => {
    const client = api();
    const services = createApiAnsweredCallServices(client, surface);
    await services.call.hangUp('call-1');
    expect(client.hangUpVoiceCall).toHaveBeenCalledWith('call-1');
  });

  it("answer a verdict through the REST client, and give back the hub's verdict", async () => {
    const client = api();
    const services = createApiAnsweredCallServices(client, surface);
    await expect(services.call.answerVerdict('call-1', 1, 'confirm', 'Edited.')).resolves.toEqual({
      n: 1,
      state: 'confirmed',
    });
    expect(client.answerVoiceCallVerdict).toHaveBeenCalledWith('call-1', 1, 'confirm', 'Edited.');
  });

  it('wcall_areq9_offer_show_on_without_this_surface_which_carries_the_audio', async () => {
    const seen = '2026-12-12T10:00:00Z';
    const client = {
      ...api(),
      listVoiceSurfaces: vi.fn(async () => [
        {
          id: 'web-1',
          label: 'Firefox on Linux',
          screen: 'desktop' as const,
          lastSeenAt: seen,
          online: true,
        },
        {
          id: 'tv-1',
          label: 'Living room TV',
          screen: 'large' as const,
          lastSeenAt: seen,
          online: true,
        },
      ]),
      showVoiceCallOn: vi.fn(async () => undefined),
    };
    const showOn = createApiAnsweredCallServices(client, surface).showOn;
    expect(await showOn?.targets()).toEqual([{ id: 'tv-1', label: 'Living room TV' }]);
    await showOn?.show('call-1', 'tv-1');
    expect(client.showVoiceCallOn).toHaveBeenCalledWith('call-1', 'tv-1');
    expect(createApiAnsweredCallServices(api(), surface).showOn).toBeUndefined();
  });

  it('have no media without the browser objects (server rendering, stories)', () => {
    expect(createApiAnsweredCallServices(api(), surface).startMedia).toBeUndefined();
  });

  it("open the media socket for this surface, at the page's ws(s) address", () => {
    const opened: string[] = [];
    const media: CallMediaDeps = {
      openSocket: url => {
        opened.push(url);
        return {
          binaryType: 'blob',
          readyState: 0,
          send: () => {},
          close: () => {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        } satisfies CallMediaSocket;
      },
      startCapture: async () => ({ stop: () => {} }),
      createPlayer: () => ({ enqueue: () => {}, stop: () => {}, close: () => {} }),
    };
    const services = createApiAnsweredCallServices(api(), surface, {
      media,
      location: { href: 'https://hub.test/tasks/7' },
    });
    createRoot(dispose => {
      services.startMedia?.('call-1', () => {});
      dispose();
    });
    expect(opened).toEqual(['wss://hub.test/api/v1/voice/calls/call-1/media?surface=web-1']);
  });

  it('capture the call from the microphone the answer opened', async () => {
    const microphone = { getTracks: () => [] } as unknown as MediaStream;
    let socket: CallMediaSocket | undefined;
    const startCapture = vi.fn(async () => ({ stop: () => {} }));
    const media: CallMediaDeps = {
      openSocket: () =>
        (socket = {
          binaryType: 'blob',
          readyState: 0,
          send: () => {},
          close: () => {},
          onopen: null,
          onmessage: null,
          onclose: null,
          onerror: null,
        } satisfies CallMediaSocket),
      startCapture,
      createPlayer: () => ({ enqueue: () => {}, stop: () => {}, close: () => {} }),
    };
    const services = createApiAnsweredCallServices(api(), surface, {
      media,
      location: { href: 'https://hub.test/tasks/7' },
    });
    await createRoot(async dispose => {
      services.startMedia?.('call-1', () => {}, microphone);
      if (socket) {
        (socket as { readyState: number }).readyState = 1;
        socket.onopen?.(new Event('open'));
      }
      await new Promise(resolve => setTimeout(resolve, 0));
      dispose();
    });
    expect(startCapture).toHaveBeenCalledWith(expect.any(Function), microphone);
  });
});
