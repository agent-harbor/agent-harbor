// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The body every `plugins-sessions` fixture shares (see README.md): read the
 * tenant's sessions through `ctx.sessions.list` and render what came back.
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
 * @param {{ panel: string, scope?: 'shared' | 'tenant', initialStatus?: string }} opts
 */
export async function runProbe(ctx, opts) {
  const id = ctx.registerPanel({
    id: opts.panel,
    title: 'Sessions probe',
    ...(opts.scope ? { scope: opts.scope } : {}),
  });
  let reads = 0;
  const where = () => `data-tenant="${attr(ctx.tenant)}" data-scope="${attr(ctx.scope)}"`;
  const read = async (/** @type {string | undefined} */ status) => {
    reads += 1;
    try {
      const sessions = await ctx.sessions.list(status !== undefined ? { status } : {});
      const listed = sessions
        .map((/** @type {any} */ s) =>
          [
            s.id,
            s.status,
            s.awaitingInput ? 'awaiting' : 'idle',
            s.description ?? '',
            s.host ?? '',
          ].join('|'),
        )
        .join(',');
      // Every field name the sessions carried, so a test can see that nothing
      // beyond the capability's fields reached the plugin.
      const fields = [...new Set(sessions.flatMap((/** @type {any} */ s) => Object.keys(s)))]
        .sort()
        .join(',');
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-read="${reads}" data-sessions="${attr(listed)}" data-fields="${attr(fields)}"></p>`,
      );
    } catch (err) {
      const e = /** @type {any} */ (err);
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-read="${reads}" data-error="${attr(e && e.code)}">${attr(e && e.message)}</p>`,
      );
    }
  };
  ctx.onEvent((/** @type {any} */ event) => {
    if (event && event.type === 'action' && event.name === 'list') {
      void read(typeof event.value === 'string' ? event.value : undefined);
    }
  });
  await read(opts.initialStatus);
}
