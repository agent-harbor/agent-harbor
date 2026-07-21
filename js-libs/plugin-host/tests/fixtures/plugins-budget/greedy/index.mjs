// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * greedy — a plugin that BREACHES the per-frame size budget on its first
 * `GREEDY_BREACH_TIMES` activations, then behaves. It mirrors the X0 flaky
 * fixture so the session's kill+restart-with-backoff supervision can be asserted
 * deterministically (via an on-disk counter). The oversized frames it pushes are
 * never delivered downstream.
 */

import { readFileSync, writeFileSync, existsSync } from 'node:fs';

export function activate(ctx) {
  const id = ctx.registerPanel({ id: 'greedy', title: 'Greedy Panel', minSize: { w: 10, h: 3 } });

  const counterFile = process.env.GREEDY_COUNTER_FILE;
  const breachTimes = Number.parseInt(process.env.GREEDY_BREACH_TIMES ?? '0', 10);

  let n = 0;
  if (counterFile) {
    if (existsSync(counterFile)) n = Number.parseInt(readFileSync(counterFile, 'utf8'), 10) || 0;
    writeFileSync(counterFile, String(n + 1));
  }

  if (n < breachTimes) {
    // A single frame far larger than the (test) per-frame size budget.
    const huge = 'x'.repeat(5000);
    ctx.pushWebFrame(id, `<div class="greedy">${huge}</div>`, 'outer');
  } else {
    ctx.pushWebFrame(id, `<div class="greedy">ok ${n}</div>`, 'outer');
  }
}
