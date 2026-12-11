// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The promotion monitor's settings, read from the options the plugin host passes
 * (`ctx.options`, protocol 1.2; specs/Plugin-Framework.md § Plugin Options). The
 * manifest (`ah-plugin.json`) declares them and the host has already checked each
 * value against its declaration and filled in the defaults, so this module only
 * turns them into what the monitor uses:
 *
 *   repos             json      the repositories to watch (`owner/name`, a bare
 *                               name in metacraft-labs, or the repository's URL
 *                               `https://github.com/owner/name`, PMON-M6)
 *   refresh-interval  duration  how often they are read (default 5m, at least 1m,
 *                               at most about 24 days)
 *   campaigns         json      session description -> its repositories (PMON-M3
 *                               reads the owners from it; its repositories are
 *                               watched too; `owner/name` or the URL)
 *   pr-red-quiet      duration  how long a red promotion pull request may go
 *                               without a push before it needs someone (default 6h)
 *
 * A `duration` reaches the plugin as the string written, in the configuration
 * duration syntax (`45s`, `30m`, `2h`, `1d`; a bare number is seconds).
 *
 * A repository named by URL is the same repository as its `owner/name`
 * spelling: one row, shown as `owner/name`. The URL spelling is the one the
 * manifest marks `format: repository-url`, so only those repositories can have
 * the fetcher's interest registered (`urlNamedRepos`, PMON-M6).
 */

import { isRepoUrl } from './forge-reader.mjs';
import { canonicalRepo } from './panel-state.mjs';

/** The refresh interval when none is configured. */
export const DEFAULT_REFRESH_MS = 5 * 60 * 1000;

/** The shortest refresh interval the monitor uses, whatever is configured. */
export const MIN_REFRESH_MS = 60 * 1000;

/**
 * The longest refresh interval the monitor uses: a timer delay past 2^31 - 1 ms
 * (about 24.8 days) overflows and fires at once, so a long interval such as
 * `30d` would otherwise poll GitHub in a tight loop.
 */
export const MAX_REFRESH_MS = 2 ** 31 - 1;

/** The pr-red quiet time when none is configured (hours). */
export const DEFAULT_RED_QUIET_HOURS = 6;

const UNIT_MS = Object.freeze({ '': 1000, s: 1000, m: 60_000, h: 3_600_000, d: 86_400_000 });

/**
 * Milliseconds of a duration in the configuration syntax, or `null` when it is
 * not one.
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

/**
 * @typedef {object} MonitorSettings
 * @property {string[]} repos the repositories to watch, in order: `repos`
 *   first, then each campaign's; one spelling per repository (a bare name is
 *   `metacraft-labs/<name>`; a URL is shown as its `owner/name`)
 * @property {number} refreshMs the poll interval
 * @property {number} redQuietHours the pr-red quiet time
 * @property {Readonly<Record<string, string[]>>} campaigns the campaign map
 */

/**
 * The monitor's settings from its options object.
 *
 * @param {Readonly<Record<string, unknown>> | undefined} options `ctx.options`
 * @returns {MonitorSettings}
 */
export function monitorSettings(options) {
  const opts = options ?? {};
  /** @type {Record<string, string[]>} */
  const campaigns = {};
  const rawCampaigns = opts['campaigns'];
  if (rawCampaigns && typeof rawCampaigns === 'object' && !Array.isArray(rawCampaigns)) {
    for (const [session, list] of Object.entries(rawCampaigns)) {
      if (Array.isArray(list)) campaigns[session] = list.filter(r => typeof r === 'string');
    }
  }
  const listed = Array.isArray(opts['repos'])
    ? opts['repos'].filter(r => typeof r === 'string')
    : [];
  // One entry per repository: a bare name and its `metacraft-labs/<name>`
  // spelling are the same repository (read once, one row, one inbox item);
  // the first spelling is kept.
  /** @type {Map<string, string>} */
  const byRepo = new Map();
  for (const spec of [...listed, ...Object.values(campaigns).flat()]) {
    const key = canonicalRepo(spec);
    if (!byRepo.has(key)) byRepo.set(key, isRepoUrl(spec) ? key : spec);
  }
  const repos = [...byRepo.values()];
  const refresh = durationMs(opts['refresh-interval']) ?? DEFAULT_REFRESH_MS;
  const quiet = durationMs(opts['pr-red-quiet']);
  return {
    repos,
    refreshMs: Math.min(Math.max(refresh, MIN_REFRESH_MS), MAX_REFRESH_MS),
    redQuietHours: quiet === null ? DEFAULT_RED_QUIET_HOURS : quiet / 3_600_000,
    campaigns,
  };
}

/**
 * The repository URLs the options name (in `repos` and in the campaign map),
 * as written, one per repository: the ones the core accepts interest in
 * (fields marked `format: repository-url`; an `owner/name` spelling has no
 * canonical form there).
 *
 * @param {Readonly<Record<string, unknown>> | undefined} options `ctx.options`
 * @returns {string[]}
 */
export function urlNamedRepos(options) {
  const opts = options ?? {};
  /** @type {unknown[]} */
  const values = Array.isArray(opts['repos']) ? [...opts['repos']] : [];
  const rawCampaigns = opts['campaigns'];
  if (rawCampaigns && typeof rawCampaigns === 'object' && !Array.isArray(rawCampaigns)) {
    for (const list of Object.values(rawCampaigns)) if (Array.isArray(list)) values.push(...list);
  }
  /** @type {Map<string, string>} */
  const byRepo = new Map();
  for (const v of values) {
    if (typeof v !== 'string' || !isRepoUrl(v)) continue;
    const key = canonicalRepo(v).toLowerCase();
    if (!byRepo.has(key)) byRepo.set(key, v);
  }
  return [...byRepo.values()];
}

/**
 * Whether two settings watch the same repositories (in any order).
 *
 * @param {MonitorSettings} a
 * @param {MonitorSettings} b
 */
export function sameRepos(a, b) {
  if (a.repos.length !== b.repos.length) return false;
  const set = new Set(a.repos);
  return b.repos.every(r => set.has(r));
}

/**
 * A poll loop that runs `run` now and then every `intervalMs`, one run at a
 * time: a refresh asked for while one is in flight runs once it ends. The
 * interval can change while it runs (the next poll is then the new interval
 * from now), so a changed `refresh-interval` option applies without restarting
 * anything. Timers are injectable for tests.
 */
export class Poller {
  /**
   * @param {{
   *   run: () => Promise<void>,
   *   setTimer?: (fn: () => void, ms: number) => unknown,
   *   clearTimer?: (handle: unknown) => void,
   *   onSchedule?: (ms: number) => void,
   * }} deps `onSchedule` is told the delay of each poll it arms (after a run,
   *   and when the interval changes), so the panel can show its next read
   */
  constructor({ run, setTimer, clearTimer, onSchedule }) {
    this.run = run;
    this.onSchedule = onSchedule ?? (() => {});
    this.setTimer = setTimer ?? ((fn, ms) => setTimeout(fn, ms));
    this.clearTimer =
      clearTimer ?? (handle => clearTimeout(/** @type {ReturnType<typeof setTimeout>} */ (handle)));
    /** @type {unknown} */
    this.timer = undefined;
    /** The interval of the armed timer, or `null` when none is armed. */
    this.scheduledMs = /** @type {number | null} */ (null);
    this.intervalMs = DEFAULT_REFRESH_MS;
    this.active = false;
    this.inFlight = false;
    this.again = false;
  }

  /**
   * Start polling: run now, then every `intervalMs`. Resolves when the first
   * run ends.
   *
   * @param {number} intervalMs
   * @returns {Promise<void>}
   */
  start(intervalMs) {
    this.intervalMs = intervalMs;
    this.active = true;
    return this.fire();
  }

  /** Stop polling; a run in flight finishes but schedules nothing. */
  stop() {
    this.active = false;
    this.disarm();
  }

  /**
   * Change the interval: the next poll is `intervalMs` from now.
   *
   * @param {number} intervalMs
   */
  setInterval(intervalMs) {
    if (intervalMs === this.intervalMs) return;
    this.intervalMs = intervalMs;
    if (this.active && !this.inFlight) this.arm();
  }

  /** Run now (or right after the run in flight), then keep the interval. */
  refreshNow() {
    if (this.active) void this.fire();
  }

  /** @private */
  async fire() {
    this.disarm();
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
    if (!this.active) return;
    if (this.again) {
      this.again = false;
      await this.fire();
      return;
    }
    this.arm();
  }

  /** @private */
  arm() {
    this.disarm();
    this.scheduledMs = this.intervalMs;
    this.timer = this.setTimer(() => {
      this.timer = undefined;
      this.scheduledMs = null;
      void this.fire();
    }, this.intervalMs);
    this.onSchedule(this.intervalMs);
  }

  /** @private */
  disarm() {
    if (this.timer !== undefined) this.clearTimer(this.timer);
    this.timer = undefined;
    this.scheduledMs = null;
  }
}
