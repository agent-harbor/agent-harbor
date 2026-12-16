// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The body every `plugins-store` fixture shares (see README.md): call the
 * `timeseries` or `storage` capability as an event asks, and render the answer.
 */

import { writeFileSync } from 'node:fs';
import { join } from 'node:path';

/** @param {unknown} v */
const attr = v =>
  String(v ?? '')
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');

/**
 * @param {any} ctx
 * @param {{ scope?: 'shared' | 'tenant' }} [opts]
 */
export async function runProbe(ctx, opts = {}) {
  const id = ctx.registerPanel({
    id: 'panel',
    title: 'Store probe',
    ...(opts.scope ? { scope: opts.scope } : {}),
  });
  let seq = 0;
  const where = () => `data-tenant="${attr(ctx.tenant)}" data-scope="${attr(ctx.scope)}"`;
  const answer = async (/** @type {any} */ req) => {
    seq += 1;
    try {
      let result;
      if (req.op === 'append') result = await ctx.timeseries.append(req.series, req.points);
      else if (req.op === 'query') result = await ctx.timeseries.query(req.series, req.query);
      else if (req.op === 'dir') result = await ctx.storage.dir();
      else if (req.op === 'write') {
        const dir = await ctx.storage.dir();
        const file = join(dir, req.name);
        writeFileSync(file, req.text);
        result = file;
      } else throw Object.assign(new Error(`unknown op ${req.op}`), { code: 'probe' });
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-seq="${seq}" data-result="${attr(JSON.stringify(result))}"></p>`,
      );
    } catch (err) {
      const e = /** @type {any} */ (err);
      ctx.pushWebFrame(
        id,
        `<p ${where()} data-seq="${seq}" data-error="${attr(e && e.code)}">${attr(e && e.message)}</p>`,
      );
    }
  };
  ctx.onEvent((/** @type {any} */ event) => {
    if (
      event &&
      event.type === 'action' &&
      event.name === 'op' &&
      typeof event.value === 'string'
    ) {
      void answer(JSON.parse(event.value));
    }
  });
  ctx.pushWebFrame(id, `<p ${where()} data-seq="0"></p>`);
}
