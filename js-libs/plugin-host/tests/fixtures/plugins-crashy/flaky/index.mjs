// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A deliberately flaky plugin: it crashes its worker the first N activations
// (tracked in a shared counter file), then activates cleanly. Used to exercise
// the host's real crash -> restart-with-backoff supervision across worker
// threads.

import { readFileSync, writeFileSync, existsSync } from 'node:fs';

export function activate(ctx) {
  const file = process.env.FLAKY_COUNTER_FILE;
  const crashTimes = Number.parseInt(process.env.FLAKY_CRASH_TIMES ?? '2', 10);

  let count = 0;
  if (file && existsSync(file)) {
    count = Number.parseInt(readFileSync(file, 'utf8') || '0', 10) || 0;
  }
  count += 1;
  if (file) writeFileSync(file, String(count));

  if (count <= crashTimes) {
    throw new Error(`intentional crash #${count}`);
  }

  const cid = ctx.registerPanel({ id: 'flaky', title: 'Flaky' });
  ctx.pushTuiFrame(cid, 'recovered');
}
