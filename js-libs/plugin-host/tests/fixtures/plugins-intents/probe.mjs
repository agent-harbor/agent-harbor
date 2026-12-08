// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The body both `plugins-intents` fixtures share (see README.md): on the
 * panel action `run`, ask `ctx.intents.run` and render the outcome.
 */

/** @param {unknown} v */
const attr = v =>
  String(v ?? '')
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');

/**
 * @param {any} ctx
 * @param {{ panel: string, scope?: 'shared' | 'tenant' }} opts
 */
export function runProbe(ctx, opts) {
  const id = ctx.registerPanel({
    id: opts.panel,
    title: 'Intents probe',
    ...(opts.scope ? { scope: opts.scope } : {}),
  });
  let runs = 0;
  ctx.onEvent(async (/** @type {any} */ event) => {
    if (!event || event.type !== 'action' || event.name !== 'run') return;
    runs += 1;
    const value = event.value ?? {};
    const where = `data-tenant="${attr(ctx.tenant)}" data-run="${runs}"`;
    try {
      await ctx.intents.run(value.url, value.viewer !== undefined ? { viewer: value.viewer } : {});
      ctx.pushWebFrame(id, `<p ${where} data-ok="true"></p>`);
    } catch (err) {
      const e = /** @type {any} */ (err);
      ctx.pushWebFrame(
        id,
        `<p ${where} data-error="${attr(e && e.code)}">${attr(e && e.message)}</p>`,
      );
    }
  });
  ctx.pushWebFrame(id, `<p data-tenant="${attr(ctx.tenant)}" data-run="0"></p>`);
}
