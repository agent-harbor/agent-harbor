// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The body every `plugins-repositories` fixture shares (see README.md): ask
 * about one repository through `ctx.repositories.query` and render what came
 * back.
 */

/** The repository and relations the probe asks about at activation. */
export const INITIAL_URL = 'git@github.com:acme/widget.git';
export const INITIAL_RELATIONS = [{ kind: 'ahead-behind', a: 'main', b: 'dev' }];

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
export async function runProbe(ctx, opts) {
  const id = ctx.registerPanel({
    id: opts.panel,
    title: 'Repositories probe',
    ...(opts.scope ? { scope: opts.scope } : {}),
  });
  let reads = 0;
  const where = () => `data-tenant="${attr(ctx.tenant)}" data-scope="${attr(ctx.scope)}"`;
  const read = async (/** @type {unknown} */ url, /** @type {unknown} */ relations) => {
    reads += 1;
    try {
      const state = await ctx.repositories.query(url, { relations });
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-read="${reads}" data-state="${attr(JSON.stringify(state))}"></p>`,
      );
    } catch (err) {
      const e = /** @type {any} */ (err);
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-read="${reads}" data-error="${attr(e && e.code)}">${attr(e && e.message)}</p>`,
      );
    }
  };
  const register = async (/** @type {unknown} */ url) => {
    reads += 1;
    try {
      const held = await ctx.repositories.registerInterest(url);
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-read="${reads}" data-registered="${attr(held.canonical)}"></p>`,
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
    if (event && event.type === 'action' && event.name === 'register') {
      void register(event.value);
      return;
    }
    if (event && event.type === 'action' && event.name === 'query') {
      const asked = typeof event.value === 'string' ? JSON.parse(event.value) : {};
      void read(asked.url, asked.relations);
    }
  });
  await read(INITIAL_URL, INITIAL_RELATIONS);
}
