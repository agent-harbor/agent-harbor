#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet pulse strip's CPU budget (specs/Fleet-Balance/Fleet-Summary.md
 * § Updates in real time → Budget): the page's main-thread time with the
 * strip live, against the same page with the strip still, measured with the
 * Chrome DevTools Protocol's Performance metrics over a window.
 *
 * Run it against a production Storybook build (`storybook build`, served
 * statically), not the dev server, whose module graph and HMR client add
 * work of their own:
 *
 *   node scripts/measure-fleet-pulse-cpu.mjs http://127.0.0.1:6066 [seconds] [--budget 2]
 *
 * For each of `components-fleetpulse--perf-still` and
 * `components-fleetpulse--perf-live` it loads the story, waits 10 s for the
 * first reads and frames, then samples TaskDuration, ScriptDuration,
 * LayoutDuration and RecalcStyleDuration over the window and prints each per
 * second of wall time and as a share of one core. It exits non-zero when the
 * live page's main-thread time exceeds the budget (percent of one core,
 * default 2).
 */

import { chromium } from 'playwright';

const args = process.argv.slice(2);
const url = (
  args.find(a => !a.startsWith('--') && /^https?:/.test(a)) ?? 'http://127.0.0.1:6066'
).replace(/\/$/, '');
const seconds = Number(args.find(a => /^\d+$/.test(a)) ?? 60);
const budgetIndex = args.indexOf('--budget');
const budget = budgetIndex >= 0 ? Number(args[budgetIndex + 1]) : 2;

const STORIES = [
  ['still', 'components-fleetpulse--perf-still'],
  ['live', 'components-fleetpulse--perf-live'],
];
const METRICS = ['TaskDuration', 'ScriptDuration', 'LayoutDuration', 'RecalcStyleDuration'];

async function measure(browser, id) {
  const page = await browser.newPage({ viewport: { width: 1280, height: 900 } });
  const cdp = await page.context().newCDPSession(page);
  await cdp.send('Performance.enable');
  await page.goto(`${url}/iframe.html?id=${id}&viewMode=story`);
  await page.waitForSelector('[data-testid="fleet-pulse-strip"]', { timeout: 60_000 });
  await page.waitForTimeout(10_000);
  const read = async () => {
    const { metrics } = await cdp.send('Performance.getMetrics');
    return Object.fromEntries(metrics.map(m => [m.name, m.value]));
  };
  const a = await read();
  const t0 = Date.now();
  await page.waitForTimeout(seconds * 1000);
  const b = await read();
  const wall = (Date.now() - t0) / 1000;
  await page.close();
  return Object.fromEntries(METRICS.map(m => [m, ((b[m] - a[m]) * 1000) / wall]));
}

const browser = await chromium.launch();
const results = {};
for (const [name, id] of STORIES) results[name] = await measure(browser, id);
await browser.close();

console.log(`Main-thread time per second of wall time over ${seconds} s (ms/s; % of one core):`);
for (const [name, r] of Object.entries(results)) {
  console.log(
    `  ${name.padEnd(5)} ` +
      METRICS.map(m => `${m.replace('Duration', '')} ${r[m].toFixed(2)} ms/s`).join(', ') +
      ` → ${(r.TaskDuration / 10).toFixed(2)} % of a core`,
  );
}
const added = (results.live.TaskDuration - results.still.TaskDuration) / 10;
const total = results.live.TaskDuration / 10;
console.log(
  `  the live strip adds ${added.toFixed(2)} % of a core; the live page uses ${total.toFixed(2)} % (budget ${budget} %)`,
);
process.exit(total > budget ? 1 : 0);
