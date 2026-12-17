// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The cloud-fit monitor's settings, read from the options the host passes
 * (`ctx.options`; specs/Workspace-Cloud-Fit-Monitor.md § Options). The host has
 * already checked each value against the manifest's declaration and filled in
 * the defaults; this module turns them into what the monitor uses, and falls
 * back to the specified default for anything it still finds unusable.
 */

import { DEFAULT_HEADROOM, DEFAULT_TIERS } from './fit.mjs';
import { checkUrl } from './records.mjs';

/** @typedef {import('./fit.mjs').Tier} Tier */

const UNIT_MS = Object.freeze({ '': 1000, s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 });

/**
 * Milliseconds of a duration in the configuration syntax (`45s`, `30m`, `2h`,
 * `14d`; a bare number is seconds), or `null` when it is not one.
 *
 * @param {unknown} raw
 * @returns {number | null}
 */
export function durationMs(raw) {
  if (typeof raw !== 'string') return null;
  const m = /^(\d+)([smhd]?)$/.exec(raw.trim());
  if (!m) return null;
  const ms = Number(m[1]) * UNIT_MS[/** @type {keyof typeof UNIT_MS} */ (m[2])];
  return Number.isFinite(ms) ? ms : null;
}

export const DEFAULT_REFRESH_MS = 5 * 60_000;
export const MIN_REFRESH_MS = 60_000;
/** A timer delay past 2^31 - 1 ms fires at once; the interval stays below it. */
export const MAX_REFRESH_MS = 2 ** 31 - 1;
export const DEFAULT_STALE_AFTER_MS = 14 * 86_400_000;
export const DEFAULT_STALE_AFTER_COMMITS = 50;
export const DEFAULT_REGRESSION_PCT = 10;

/**
 * @typedef {{
 *   repos: { name: string, url: string }[],
 *   tiers: readonly Tier[],
 *   targetTiers: string[],
 *   headroom: number,
 *   staleAfterMs: number,
 *   staleAfterCommits: number,
 *   regressionPct: number,
 *   refreshMs: number,
 * }} MonitorSettings
 */

const TIER_ID_RE = /^[a-z0-9][a-z0-9-]{0,63}$/;

/**
 * A repository's name from its URL: the last path segment without `.git`.
 *
 * @param {string} url
 */
export function nameOfUrl(url) {
  const last = new URL(url).pathname.split('/').filter(Boolean).pop() ?? url;
  return last.replace(/\.git$/, '');
}

/**
 * The `tiers` option, each entry checked; the defaults when absent, empty or
 * entirely invalid (an invalid entry is dropped).
 *
 * @param {unknown} raw
 * @returns {readonly Tier[]}
 */
function tiersOf(raw) {
  if (!Array.isArray(raw)) return DEFAULT_TIERS;
  /** @type {Tier[]} */
  const out = [];
  const seen = new Set();
  for (const t of raw) {
    if (!t || typeof t !== 'object') continue;
    const { id, name, vcpu, ramGiB, swapGiB, diskGiB, note, billing } =
      /** @type {Record<string, unknown>} */ (t);
    const pos = (/** @type {unknown} */ n) => typeof n === 'number' && Number.isFinite(n) && n > 0;
    if (typeof id !== 'string' || !TIER_ID_RE.test(id) || seen.has(id)) continue;
    if (typeof name !== 'string' || name.length === 0 || name.length > 64) continue;
    if (!pos(vcpu) || !pos(ramGiB) || !pos(diskGiB)) continue;
    seen.add(id);
    out.push({
      id,
      name,
      vcpu: /** @type {number} */ (vcpu),
      ramGiB: /** @type {number} */ (ramGiB),
      ...(typeof swapGiB === 'number' && swapGiB >= 0 ? { swapGiB } : {}),
      diskGiB: /** @type {number} */ (diskGiB),
      ...(typeof note === 'string' && note.length <= 128 ? { note } : {}),
      ...(typeof billing === 'string' && billing.length <= 512 ? { billing } : {}),
    });
  }
  return out.length > 0 ? out : DEFAULT_TIERS;
}

/**
 * @param {unknown} raw
 * @param {number} fallback
 * @param {number} min
 * @param {number} max
 */
function intIn(raw, fallback, min, max) {
  const n = typeof raw === 'string' ? Number(raw) : raw;
  return typeof n === 'number' && Number.isInteger(n) && n >= min && n <= max ? n : fallback;
}

/**
 * The monitor's settings from its options object.
 *
 * @param {Readonly<Record<string, unknown>> | undefined} options `ctx.options`
 * @returns {MonitorSettings}
 */
export function monitorSettings(options) {
  const o = options ?? {};
  /** @type {{ name: string, url: string }[]} */
  const repos = [];
  const seen = new Set();
  if (Array.isArray(o['repos'])) {
    for (const u of o['repos']) {
      try {
        const url = checkUrl(u);
        const key = url.replace(/\.git$/, '').replace(/\/$/, '').toLowerCase();
        if (seen.has(key)) continue;
        seen.add(key);
        repos.push({ name: nameOfUrl(url), url });
      } catch {
        // Not an https URL without credentials: not watched.
      }
    }
  }
  const tiers = tiersOf(o['tiers']);
  const ids = new Set(tiers.map(t => t.id));
  const targetTiers = Array.isArray(o['target-tiers'])
    ? [...new Set(o['target-tiers'].filter(t => typeof t === 'string' && ids.has(t)))]
    : [];
  const refresh = durationMs(o['refresh-interval']) ?? DEFAULT_REFRESH_MS;
  return {
    repos,
    tiers,
    targetTiers,
    headroom: intIn(o['headroom'], DEFAULT_HEADROOM, 0, 50),
    staleAfterMs: durationMs(o['stale-after']) ?? DEFAULT_STALE_AFTER_MS,
    staleAfterCommits: intIn(o['stale-after-commits'], DEFAULT_STALE_AFTER_COMMITS, 0, 1_000_000),
    regressionPct: intIn(o['regression-threshold'], DEFAULT_REGRESSION_PCT, 1, 10_000),
    refreshMs: Math.min(Math.max(refresh, MIN_REFRESH_MS), MAX_REFRESH_MS),
  };
}

/**
 * A repository URL as the key a record's `url` matches: lower case, no
 * trailing slash or `.git`.
 *
 * @param {string} url
 */
export function urlKey(url) {
  return url.replace(/\/$/, '').replace(/\.git$/, '').toLowerCase();
}

/**
 * A poll loop: `run` now and then every `intervalMs`, one run at a time. A
 * run asked for while one is in flight (a spool file arrived, an option
 * changed) runs once that one ends. Timers are injectable for tests.
 */
export class Poller {
  /**
   * @param {{
   *   run: () => Promise<void>,
   *   setTimer?: (fn: () => void, ms: number) => unknown,
   *   clearTimer?: (handle: unknown) => void,
   * }} deps
   */
  constructor({ run, setTimer, clearTimer }) {
    this.run = run;
    this.setTimer = setTimer ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer =
      clearTimer ?? (handle => clearTimeout(/** @type {ReturnType<typeof setTimeout>} */ (handle)));
    /** @type {unknown} */
    this.timer = undefined;
    this.intervalMs = DEFAULT_REFRESH_MS;
    this.inFlight = false;
    this.again = false;
  }

  /** Run now, then every `intervalMs`. Resolves when the first run ends. @param {number} intervalMs */
  start(intervalMs) {
    this.intervalMs = intervalMs;
    return this.fire();
  }

  /** A new interval, counted from now. @param {number} intervalMs */
  setInterval(intervalMs) {
    if (intervalMs === this.intervalMs) return;
    this.intervalMs = intervalMs;
    if (!this.inFlight) this.arm();
  }

  /** Run now, or right after the run in flight. */
  refreshNow() {
    void this.fire();
  }

  /** @private */
  async fire() {
    if (this.timer !== undefined) this.clearTimer(this.timer);
    this.timer = undefined;
    if (this.inFlight) {
      this.again = true;
      return;
    }
    this.inFlight = true;
    try {
      await this.run();
    } catch {
      // `run` shows its own error state; the loop keeps going.
    } finally {
      this.inFlight = false;
    }
    if (this.again) {
      this.again = false;
      await this.fire();
      return;
    }
    this.arm();
  }

  /** @private */
  arm() {
    if (this.timer !== undefined) this.clearTimer(this.timer);
    this.timer = this.setTimer(() => {
      this.timer = undefined;
      void this.fire();
    }, this.intervalMs);
  }
}
