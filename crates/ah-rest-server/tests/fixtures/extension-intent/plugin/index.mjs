// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// The M9d end-to-end fixture: a panel whose `run` action asks the core for an
// intent (`ctx.intents.run`, the `intent/run` path) with the viewer the widget
// is shown in. Its panel announces READY when the host serves it, so the test
// knows the host runs this plugin before it clicks.

const READY = 'INTENT_PANEL_READY';

export async function activate(ctx) {
  const id = ctx.registerPanel({ id: 'panel', title: 'Intent panel' });
  ctx.pushWebFrame(id, `<p data-ready="true">${READY}</p>`);
  ctx.onEvent(async event => {
    if (!event || event.type !== 'action' || event.name !== 'run') return;
    const value = event.value ?? {};
    try {
      await ctx.intents.run(value.url, value.viewer !== undefined ? { viewer: value.viewer } : {});
      ctx.pushWebFrame(id, '<p data-ok="true"></p>');
    } catch (err) {
      const code = /** @type {any} */ (err)?.code ?? 'error';
      ctx.pushWebFrame(id, `<p data-error="${code}"></p>`);
    }
  });
}
