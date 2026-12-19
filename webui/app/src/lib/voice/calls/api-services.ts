/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The production `CallsServices` of the rings ViewModel (rings.ts): the hub's
 * ring stream over the browser's `EventSource`, the responses through the
 * REST client, the microphone through `getUserMedia`, and this tab's surface
 * (specs/WebUI-PRD.md § Incoming Calls, WCALL-AREQ1–3;
 * specs/REST-Service/API.md § Voice Input, TTS, and Calls).
 *
 * Every browser object is an option with the browser's own as its default,
 * so the tests run it without a network or a microphone and server rendering
 * runs it with neither (no ring stream is followed there).
 */

import { parseVoiceRingEvent, VOICE_RING_SSE_EVENTS } from '@agent-harbor/rest-client';
import type { ApiClient } from '@agent-harbor/rest-client';

import { CALL_AUDIO } from './media';
import { createDeviceNameService, readDeviceName, type DeviceNameService } from './device-name';
import {
  browserLargeScreenOptions,
  createLargeScreenService,
  readLargeScreen,
  type LargeScreenService,
} from './large-screen-mode';
import {
  browserSurfaceCapabilities,
  readBrowserEnvironment,
  type SurfaceEnvironment,
} from './surface-declaration';
import type { CallsServices, MicrophoneResult, Surface } from './rings';

/** The REST client's methods the services use. */
export type CallsApi = Pick<ApiClient, 'voiceRingEventsUrl' | 'respondToVoiceRing'> &
  Partial<Pick<ApiClient, 'declareVoiceSurface' | 'startInboxVoiceMode' | 'stopInboxVoiceMode'>>;

export interface ApiCallsServicesOptions {
  /** The `EventSource` constructor; absent, no ring stream is followed. */
  EventSource?: typeof EventSource;
  /** Where the tab keeps its surface id: the tab's `sessionStorage`. */
  storage?: Storage;
  /** The browser's user agent, for the surface's label. */
  userAgent?: string;
  /** The microphone's `navigator.mediaDevices`; absent, it is unavailable. */
  mediaDevices?: MediaDevices;
  /** Whether the page is a secure context (`getUserMedia` needs one). */
  secureContext?: boolean;
  /** "This device's name" (Settings → Calls); absent: the browser and the OS. */
  deviceName?: string | undefined;
  /**
   * What the browser tells about this tab, for its surface's capabilities
   * (VCP-M1i); with it, and a client that can declare, the tab declares its
   * surface before it follows the ring stream.
   */
  environment?: SurfaceEnvironment | undefined;
}

/** The key of this tab's surface id in its `sessionStorage`. */
export const SURFACE_ID_KEY = 'ah.calls.surface-id';

/**
 * This tab's surface. Its id lives in the tab's `sessionStorage`, so a reload
 * of the tab answers as the same surface while another tab is another one
 * (the hub's 409 names the surface that answered first, and "Answered on …"
 * must not name this tab to itself). Without storage, the id lasts the page.
 */
function tabSurface(storage: Storage | undefined, userAgent: string): Surface {
  let id: string | null = null;
  try {
    id = storage?.getItem(SURFACE_ID_KEY) ?? null;
  } catch {
    id = null; // storage refused (a private window): the id lasts the page
  }
  if (!id) {
    id = `web-${globalThis.crypto.randomUUID()}`;
    try {
      storage?.setItem(SURFACE_ID_KEY, id);
    } catch {
      // As above: kept for this page only.
    }
  }
  return { id, label: surfaceLabel(userAgent) };
}

/**
 * "Firefox on Linux": the browser and the system a user recognises their tab
 * by in "Answered on …". The checks go from the most specific token, because
 * user agents carry each other's names (Edge says Chrome and Safari; Chrome
 * says Safari); see
 * https://developer.mozilla.org/en-US/docs/Web/HTTP/Headers/User-Agent#browser_name_and_version
 */
export function surfaceLabel(userAgent: string): string {
  const browser = /Edg\//.test(userAgent)
    ? 'Edge'
    : /Firefox\//.test(userAgent)
      ? 'Firefox'
      : /Chrome\//.test(userAgent)
        ? 'Chrome'
        : /Safari\//.test(userAgent)
          ? 'Safari'
          : undefined;
  const system = /Android/.test(userAgent)
    ? 'Android'
    : /iPhone|iPad/.test(userAgent)
      ? 'iOS'
      : /Mac OS X/.test(userAgent)
        ? 'macOS'
        : /Windows/.test(userAgent)
          ? 'Windows'
          : /Linux/.test(userAgent)
            ? 'Linux'
            : undefined;
  if (!browser) return 'This browser';
  return system ? `${browser} on ${system}` : browser;
}

/** Asks for the microphone as the call will use it, and keeps the stream for
 * the call's capture, so it is opened once; tells a refusal from a missing
 * device.
 * https://developer.mozilla.org/en-US/docs/Web/API/MediaDevices/getUserMedia#exceptions */
async function askMicrophone(mediaDevices: MediaDevices | undefined): Promise<MicrophoneResult> {
  if (!mediaDevices?.getUserMedia) return { granted: false, reason: 'unavailable' };
  try {
    const stream = await mediaDevices.getUserMedia({ audio: CALL_AUDIO });
    return {
      granted: true,
      stream,
      release: () => {
        for (const track of stream.getTracks()) track.stop();
      },
    };
  } catch (error) {
    const name = error instanceof Error ? error.name : '';
    return {
      granted: false,
      reason: name === 'NotAllowedError' || name === 'SecurityError' ? 'denied' : 'unavailable',
    };
  }
}

export function createApiCallsServices(
  api: CallsApi,
  options: ApiCallsServicesOptions = {},
): CallsServices {
  const tab = tabSurface(options.storage, options.userAgent ?? '');
  const surface = options.deviceName ? { ...tab, label: options.deviceName } : tab;
  return {
    surface,
    secureContext: options.secureContext ?? true,
    subscribeRings(onEvent) {
      const Source = options.EventSource;
      if (!Source) return () => undefined;
      let open = true;
      let source: EventSource | undefined;
      const follow = (url: string) => {
        if (!open) return;
        const opened = new Source(url);
        source = opened;
        for (const name of Object.values(VOICE_RING_SSE_EVENTS)) {
          opened.addEventListener(name, event => {
            if (!open) return;
            const frame = parseVoiceRingEvent(name, (event as MessageEvent<string>).data);
            if (frame) onEvent(frame);
          });
        }
      };
      // The tab declares its surface first, so the hub knows it when the
      // stream names it (Voice-Channel.md § Surface capabilities). A refused
      // declaration still rings: the stream does not depend on it.
      const declare = api.declareVoiceSurface;
      if (declare && options.environment) {
        void declare
          .call(api, surface.id, {
            label: surface.label,
            ...browserSurfaceCapabilities(options.environment),
          })
          .catch(() => undefined)
          .then(() => follow(api.voiceRingEventsUrl(surface.id)));
      } else {
        follow(api.voiceRingEventsUrl());
      }
      // On a dropped connection the EventSource reconnects by itself, and the
      // stream starts again with what still rings (API.md: the snapshot first).
      return () => {
        open = false;
        source?.close();
      };
    },
    respond: (ring, response, laterUntil) =>
      api.respondToVoiceRing(ring, response, surface, laterUntil),
    requestMicrophone: () => askMicrophone(options.mediaDevices),
    wait: ms => new Promise(resolve => setTimeout(resolve, ms)),
    ...inboxModeRoutes(api),
  };
}

/** The inbox voice mode's routes, when the client has them (WCALL-AREQ6). */
function inboxModeRoutes(api: CallsApi): Pick<CallsServices, 'startInboxMode' | 'stopInboxMode'> {
  const start = api.startInboxVoiceMode;
  const stop = api.stopInboxVoiceMode;
  if (!start || !stop) return {};
  return {
    startInboxMode: (on: Surface) => start.call(api, on),
    stopInboxMode: () => stop.call(api),
  };
}

/** The services of this browser tab: its `EventSource`, `sessionStorage`,
 * user agent, microphone and secure context. */
export function createBrowserCallsServices(api: CallsApi): CallsServices {
  const browser = typeof window !== 'undefined';
  let storage: Storage | undefined;
  try {
    storage = browser ? window.sessionStorage : undefined;
  } catch {
    storage = undefined;
  }
  let browserStorage: Storage | undefined;
  try {
    browserStorage = browser ? window.localStorage : undefined;
  } catch {
    browserStorage = undefined;
  }
  return createApiCallsServices(api, {
    ...(browser && typeof EventSource !== 'undefined' ? { EventSource } : {}),
    ...(storage ? { storage } : {}),
    deviceName: readDeviceName(browserStorage),
    // Large-screen mode on this device declares `screen = "large"` (WCALL-AREQ9).
    environment: readBrowserEnvironment(readLargeScreen(browserStorage)),
    userAgent: browser ? navigator.userAgent : '',
    ...(browser && navigator.mediaDevices ? { mediaDevices: navigator.mediaDevices } : {}),
    secureContext: browser ? window.isSecureContext : false,
  });
}

/**
 * "This device's name" for Settings → Calls: kept in the browser's
 * `localStorage`, and declared to the hub as this tab's surface's label when
 * it is saved (`lib/voice/calls/device-name.ts`).
 */
export function createBrowserDeviceNameService(
  api: Pick<ApiClient, 'declareVoiceSurface'>,
): DeviceNameService {
  const browser = typeof window !== 'undefined';
  let local: Storage | undefined;
  let session: Storage | undefined;
  try {
    local = browser ? window.localStorage : undefined;
    session = browser ? window.sessionStorage : undefined;
  } catch {
    local = undefined;
  }
  const tab = tabSurface(session, browser ? navigator.userAgent : '');
  return createDeviceNameService({
    storage: local,
    defaultName: tab.label,
    declare: label => api.declareVoiceSurface(tab.id, { label }),
  });
}

/**
 * Large-screen mode for Settings → Calls: kept in the browser's `localStorage`,
 * and declared to the hub as this tab's surface's screen when it changes
 * (`lib/voice/calls/large-screen-mode.ts`).
 */
export function createBrowserLargeScreenService(
  api: Pick<ApiClient, 'declareVoiceSurface'>,
): LargeScreenService {
  const browser = typeof window !== 'undefined';
  let session: Storage | undefined;
  try {
    session = browser ? window.sessionStorage : undefined;
  } catch {
    session = undefined;
  }
  const tab = tabSurface(session, browser ? navigator.userAgent : '');
  const options = browserLargeScreenOptions();
  return createLargeScreenService({
    ...options,
    declare: async on => {
      const environment = readBrowserEnvironment(on);
      const screen = environment ? browserSurfaceCapabilities(environment).screen : undefined;
      if (!screen) return;
      // A declaration names the surface: the device's name, else the browser's.
      await api.declareVoiceSurface(tab.id, {
        label: readDeviceName(options.storage) ?? tab.label,
        screen,
      });
    },
  });
}
