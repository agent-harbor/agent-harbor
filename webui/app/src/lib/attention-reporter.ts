/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The WebUI's client attention reporter (specs/UI-Introspection-and-Steering-Broker.md
 * § Client Attention Reports; specs/Notification-Routing.md § Whereabouts).
 *
 * While the app runs, it tells the server whether the user is at this tab:
 * page visibility, window focus and the time of the last keyboard or pointer
 * input. Notification Routing uses it to ring the screen the user is at
 * before trying their phone or a chat channel.
 *
 * Timing: a report every {@link ATTENTION_REPORT_INTERVAL_MS} and at once when
 * visibility or focus changes; input moves `last_input_at` at most once per
 * {@link INPUT_THROTTLE_MS}, so typing is not a request per key. On `pagehide`
 * the report is withdrawn (best effort; the server's 60 s lease covers a
 * crash).
 *
 * Identity: `device_id` is a random id per browser profile (localStorage),
 * `client_id` one per tab (sessionStorage). A report carries no document,
 * path or title.
 */

export const ATTENTION_REPORT_INTERVAL_MS = 20_000;
export const INPUT_THROTTLE_MS = 5_000;
const DEVICE_KEY = 'ah.attention.device_id';
const CLIENT_KEY = 'ah.attention.client_id';

/** The body of `PUT /api/v1/ui/clients/{client_id}`. */
export interface AttentionReport {
  device_id: string;
  device_label: string | null;
  surface: 'webui' | 'pwa' | 'gui';
  front_end_id: string;
  visible: boolean;
  focused: boolean;
  last_input_at: string;
  locked: boolean | null;
  push_subscription_id: string | null;
}

/** How the reporter reaches the server; the app passes its API client's calls. */
export interface AttentionTransport {
  put(clientId: string, report: AttentionReport): Promise<void>;
  remove(clientId: string): Promise<void>;
}

export interface AttentionReporterOptions {
  /** `pwa` when the app runs installed (display-mode standalone). */
  surface?: AttentionReport['surface'];
  /** The FES-M0 front-end descriptor id; the WebUI and the PWA are `ah-webui`. */
  frontEndId?: string;
  deviceLabel?: string | null;
  intervalMs?: number;
  /** The desktop app's OS bridge; detected when omitted. */
  osBridge?: OsAttentionBridge | null;
  now?: () => number;
}

/** The desktop app's bridge (electron-app/src/renderer/preload.ts). */
export interface OsAttentionBridge {
  current(): Promise<{ locked: boolean | null; idleSecs: number | null }>;
  onChange(
    listener: (state: { locked: boolean | null; idleSecs: number | null }) => void,
  ): () => void;
}

/** The bridge, when the WebUI runs inside the desktop app. */
export function osAttentionBridge(): OsAttentionBridge | undefined {
  try {
    const bridge = (window as unknown as { agentHarborAttention?: OsAttentionBridge })
      .agentHarborAttention;
    return bridge && typeof bridge.onChange === 'function' ? bridge : undefined;
  } catch {
    return undefined;
  }
}

export interface AttentionReporter {
  /** The ids this tab reports under. */
  readonly clientId: string;
  readonly deviceId: string;
  /** Stop reporting, withdraw the report and remove every listener. */
  stop(): void;
}

function randomId(): string {
  if (typeof crypto !== 'undefined' && typeof crypto.randomUUID === 'function') {
    return crypto.randomUUID();
  }
  return `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`;
}

/** Read or create an id in `storage`; storage that throws (private mode) yields a fresh id. */
function storedId(storage: Storage | undefined, key: string): string {
  try {
    const existing = storage?.getItem(key);
    if (existing) return existing;
    const id = randomId();
    storage?.setItem(key, id);
    return id;
  } catch {
    return randomId();
  }
}

function safeStorage(kind: 'localStorage' | 'sessionStorage'): Storage | undefined {
  try {
    return typeof window !== 'undefined' ? window[kind] : undefined;
  } catch {
    return undefined;
  }
}

/** Whether the app runs as an installed PWA. */
export function detectSurface(): AttentionReport['surface'] {
  try {
    if (
      typeof window !== 'undefined' &&
      window.matchMedia?.('(display-mode: standalone)').matches
    ) {
      return 'pwa';
    }
  } catch {
    // matchMedia unavailable: treat as a browser tab.
  }
  return 'webui';
}

/** Start reporting this tab's attention through `transport`. */
export function startAttentionReporter(
  transport: AttentionTransport,
  options: AttentionReporterOptions = {},
): AttentionReporter {
  const now = options.now ?? (() => Date.now());
  const intervalMs = options.intervalMs ?? ATTENTION_REPORT_INTERVAL_MS;
  const deviceId = storedId(safeStorage('localStorage'), DEVICE_KEY);
  const clientId = storedId(safeStorage('sessionStorage'), CLIENT_KEY);
  const osBridge =
    options.osBridge === undefined ? osAttentionBridge() : (options.osBridge ?? undefined);
  // Inside the desktop app the report is the app's (FES-M0 `ah-gui`).
  const surface = options.surface ?? (osBridge ? 'gui' : detectSurface());
  const frontEndId = options.frontEndId ?? (osBridge ? 'ah-gui' : 'ah-webui');
  let osLocked: boolean | null = null;
  let osIdleSecs: number | null = null;

  let lastInputAt = now();
  let lastInputReported = lastInputAt;
  let stopped = false;

  const visible = () => typeof document === 'undefined' || document.visibilityState !== 'hidden';
  const focused = () => typeof document !== 'undefined' && document.hasFocus();

  const report = () => {
    if (stopped) return;
    lastInputReported = lastInputAt;
    const body: AttentionReport = {
      device_id: deviceId,
      device_label: options.deviceLabel ?? null,
      surface,
      front_end_id: frontEndId,
      visible: visible(),
      focused: focused(),
      // The OS idle time says when the device last saw input anywhere; the
      // device's last input is the later of that and this tab's.
      last_input_at: new Date(
        osIdleSecs === null ? lastInputAt : Math.max(lastInputAt, now() - osIdleSecs * 1000),
      ).toISOString(),
      locked: osLocked,
      push_subscription_id: null,
    };
    // A report is advisory: a failed one is dropped and the next one tries again.
    void Promise.resolve()
      .then(() => transport.put(clientId, body))
      .catch(() => undefined);
  };

  const onInput = () => {
    lastInputAt = now();
    if (lastInputAt - lastInputReported >= INPUT_THROTTLE_MS) report();
  };
  const onFocus = () => {
    // Gaining focus counts as input (spec § Whereabouts).
    lastInputAt = now();
    report();
  };
  const onChange = () => report();
  const onHide = () => stop();

  const inputEvents = ['keydown', 'pointerdown', 'wheel', 'touchstart'] as const;
  for (const e of inputEvents)
    window.addEventListener(e, onInput, { passive: true, capture: true });
  window.addEventListener('focus', onFocus);
  window.addEventListener('blur', onChange);
  document.addEventListener('visibilitychange', onChange);
  window.addEventListener('pagehide', onHide);
  const timer = setInterval(report, intervalMs);
  let unsubscribeOs: (() => void) | undefined;
  if (osBridge) {
    const applyOs = (state: { locked: boolean | null; idleSecs: number | null }) => {
      const lockChanged = state.locked !== osLocked;
      osLocked = state.locked;
      osIdleSecs = state.idleSecs;
      if (lockChanged) report();
    };
    try {
      unsubscribeOs = osBridge.onChange(applyOs);
      void osBridge.current().then(applyOs, () => undefined);
    } catch {
      // A broken bridge leaves the report as a plain browser's.
    }
  }
  report();

  function stop() {
    if (stopped) return;
    stopped = true;
    clearInterval(timer);
    unsubscribeOs?.();
    for (const e of inputEvents) window.removeEventListener(e, onInput, { capture: true });
    window.removeEventListener('focus', onFocus);
    window.removeEventListener('blur', onChange);
    document.removeEventListener('visibilitychange', onChange);
    window.removeEventListener('pagehide', onHide);
    void Promise.resolve()
      .then(() => transport.remove(clientId))
      .catch(() => undefined);
  }

  return { clientId, deviceId, stop };
}
