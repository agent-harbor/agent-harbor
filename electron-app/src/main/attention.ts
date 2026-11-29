/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The desktop app's half of the client attention report
 * (specs/UI-Introspection-and-Steering-Broker.md § Client Attention Reports;
 * Notification Routing A.10a). The WebUI inside the window sends the report;
 * this module gives it what only the main process can know: the OS lock
 * state and the OS idle time, from Electron's powerMonitor
 * (https://www.electronjs.org/docs/latest/api/power-monitor).
 *
 * The three conditions the Agent-Harbor-GUI owner set (2026-11-27):
 * - N1: `lock-screen` / `unlock-screen` fire on macOS and Windows only. On
 *   Linux the lock state is reported as unknown (`null`).
 * - N2: on Linux `getSystemIdleTime()` can read 0 forever (Wayland). An idle
 *   time stuck at 0 there is unknown, not active; `getSystemIdleState()` is
 *   the cross-check.
 * - N3: the renderer gets one narrow, read-only bridge
 *   (`agentHarborAttention.current()` / `.onChange(cb)`), never powerMonitor.
 */

/** What the renderer learns. `null` means the OS cannot tell. */
export interface OsAttention {
  locked: boolean | null;
  idleSecs: number | null;
}

/** The part of Electron's powerMonitor this module uses. */
export interface PowerMonitorLike {
  on(event: 'lock-screen' | 'unlock-screen', listener: () => void): unknown;
  getSystemIdleTime(): number;
  getSystemIdleState(idleThreshold: number): 'active' | 'idle' | 'locked' | 'unknown';
}

/** How often the idle time is sampled. */
export const IDLE_SAMPLE_MS = 5_000;
/** Linux zero-idle samples in a row after which idle time counts as unknown. */
const LINUX_STUCK_ZERO_SAMPLES = 3;

/**
 * Track the OS attention state and call `publish` on every change. Returns
 * the current-state getter and a stop function.
 */
export function startOsAttention(
  powerMonitor: PowerMonitorLike,
  platform: NodeJS.Platform,
  publish: (state: OsAttention) => void,
  setTimer: (fn: () => void, ms: number) => { stop(): void } = (fn, ms) => {
    const handle = setInterval(fn, ms);
    return { stop: () => clearInterval(handle) };
  },
): { current(): OsAttention; stop(): void } {
  const lockEventsWork = platform === 'darwin' || platform === 'win32';
  let state: OsAttention = { locked: lockEventsWork ? false : null, idleSecs: null };
  let zeroRun = 0;

  const set = (next: OsAttention) => {
    if (next.locked !== state.locked || next.idleSecs !== state.idleSecs) {
      state = next;
      publish(state);
    }
  };

  if (lockEventsWork) {
    powerMonitor.on('lock-screen', () => set({ ...state, locked: true }));
    powerMonitor.on('unlock-screen', () => set({ ...state, locked: false }));
  }

  const sample = () => {
    let idle: number | null;
    try {
      idle = powerMonitor.getSystemIdleTime();
    } catch {
      idle = null;
    }
    if (platform === 'linux' && idle === 0) {
      zeroRun += 1;
      if (zeroRun >= LINUX_STUCK_ZERO_SAMPLES) {
        // Stuck at 0: unknown, unless the idle state says otherwise.
        let idleState: string = 'unknown';
        try {
          idleState = powerMonitor.getSystemIdleState(60);
        } catch {
          idleState = 'unknown';
        }
        idle = idleState === 'active' && zeroRun === LINUX_STUCK_ZERO_SAMPLES ? 0 : null;
      }
    } else {
      zeroRun = 0;
    }
    // Idle seconds move every sample; publish them coarsely (10 s buckets)
    // so the renderer is not woken every 5 s for nothing.
    const bucketed = idle === null ? null : Math.floor(idle / 10) * 10;
    set({ ...state, idleSecs: bucketed });
  };
  sample();
  const timer = setTimer(sample, IDLE_SAMPLE_MS);

  return { current: () => state, stop: () => timer.stop() };
}
