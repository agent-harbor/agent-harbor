#!/usr/bin/env node
/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The fleet dialog's fold (specs/Fleet-Balance/Fleet-Summary.md § The tree
 * of details → The fold): the verdict ("The current bottleneck is …") must
 * be visible without scrolling at the dialog's default size and at the
 * minimum supported viewport height, 600 px. For each story and viewport it
 * opens the story, measures the verdict's bottom edge against the bottom of
 * the dialog's visible body, and exits non-zero when any is below it.
 *
 *   node scripts/check-fleet-dialog-fold.mjs http://127.0.0.1:6066
 */

import { chromium } from 'playwright';

const url = (process.argv[2] ?? 'http://127.0.0.1:6066').replace(/\/$/, '');
const STORIES = [
  'components-fleetpulse--dialog-on-target',
  'components-fleetpulse--dialog-simulated',
  'components-fleetpulse--dialog-near-limit',
  'components-fleetpulse--dialog-remedies-left',
  'components-fleetpulse--dialog-acquisition-capped',
  'components-fleetpulse--dialog-simulated-today',
  'components-fleetpulse--dialog-from-cpu',
];
const VIEWPORTS = [
  { width: 1280, height: 600 },
  { width: 1280, height: 800 },
  { width: 480, height: 600 },
  { width: 400, height: 700 },
];

const browser = await chromium.launch();
let failed = 0;
for (const viewport of VIEWPORTS) {
  const page = await browser.newPage({ viewport });
  for (const id of STORIES) {
    await page.goto(`${url}/iframe.html?id=${id}&viewMode=story`);
    await page.waitForSelector('[data-testid=fleet-balance]', { timeout: 60_000 });
    await page.waitForTimeout(1500);
    const m = await page.evaluate(() => {
      const verdict =
        document.querySelector('[data-testid=fleet-headline]') ??
        document.querySelector('[data-testid=fleet-balance-unavailable]') ??
        document.querySelector('[data-testid=fleet-balance]');
      const dialog = document.querySelector('[data-testid=fleet-dialog]');
      // The scrolling body: the verdict's nearest scrolling ancestor inside the dialog.
      let body = verdict?.parentElement ?? null;
      while (
        body &&
        body !== dialog &&
        getComputedStyle(body).overflowY !== 'auto' &&
        getComputedStyle(body).overflowY !== 'scroll'
      )
        body = body.parentElement;
      const v = verdict.getBoundingClientRect();
      const b = (body ?? dialog).getBoundingClientRect();
      return {
        verdictBottom: Math.round(v.bottom),
        visibleBottom: Math.round(Math.min(b.bottom, innerHeight)),
      };
    });
    const ok = m.verdictBottom <= m.visibleBottom;
    if (!ok) failed++;
    console.log(
      `${ok ? 'ok  ' : 'FAIL'} ${viewport.width}x${viewport.height} ${id}: verdict bottom ${m.verdictBottom} px, visible to ${m.visibleBottom} px`,
    );
  }
  await page.close();
}
await browser.close();
process.exit(failed ? 1 : 0);
