// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * event-panel — a LIVE reference plugin for the X1 event round-trip. It renders
 * an interactive box (a `data-ah-action` button + a `data-ah-model` input) and,
 * on each forwarded `contribution/event`, updates its state and pushes a new
 * frame. The handler runs only here, in the worker — never in the browser.
 */

export function activate(ctx) {
  const id = ctx.registerPanel({ id: 'live', title: 'Live Panel', minSize: { w: 24, h: 4 } });

  // Deterministic starting state from the injected seed.
  let tick = ctx.clock.seed;
  let note = 'kept';

  const render = () =>
    ctx.pushWebFrame(
      id,
      `<div id="root" class="live-panel">` +
        `<h2>Live</h2>` +
        `<p id="ticks">tick ${tick}</p>` +
        `<input id="note" data-ah-model="note" value="${note}">` +
        `<button data-ah-action="refresh">Refresh</button>` +
        `</div>`,
      'outer',
    );

  render();

  ctx.onEvent(event => {
    if (event.type === 'action' && event.name === 'refresh') {
      tick += 1;
      render();
    } else if (event.type === 'input' && event.name === 'note') {
      note = String(event.value ?? '');
      render();
    }
  });
}
