// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * hello-panel — the trivial reference plugin for the experimental Plugin
 * Framework. It registers one `panel` contribution and pushes one static frame
 * on each surface, exercising the whole X0 loop end to end.
 *
 * Plain ESM JavaScript so it loads directly in a worker with no build step.
 */

export function activate(ctx) {
  const contributionId = ctx.registerPanel({
    id: 'hello',
    title: 'Hello Panel',
    minSize: { w: 20, h: 3 },
  });

  // Deterministic content: the fixed seed stands in for a "tick" counter so the
  // produced frame is byte-exact against the golden packet.
  const tick = ctx.clock.seed;

  ctx.pushWebFrame(
    contributionId,
    `<div class="hello-panel"><h2>Hello, Panel!</h2><p>tick ${tick}</p></div>`,
    'outer',
  );

  const ESC = String.fromCharCode(27);
  ctx.pushTuiFrame(contributionId, `${ESC}[1mHello${ESC}[0m Panel`);
}
