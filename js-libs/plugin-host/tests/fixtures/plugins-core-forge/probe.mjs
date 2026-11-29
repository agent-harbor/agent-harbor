// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The body both `plugins-core-forge` fixtures share (see README.md): list the
 * `forge.provider` providers for a GitHub repository, call the core's
 * `core:github` `compareRefs` through the broker, and render what came back
 * as one JSON frame.
 */

const REPO = { provider: 'github', owner: 'metacraft-labs', name: 'nim-faststreams' };

/** @param {any} ctx */
export async function runProbe(ctx) {
  const id = ctx.registerPanel({ id: 'panel', title: 'Core forge probe' });
  const providers = await ctx.listProviders('forge.provider', REPO);
  let result;
  try {
    result = {
      ok: true,
      value: await ctx.invokeService('forge.provider', 'core:github', 'compareRefs', {
        repo: REPO,
        base: 'dev',
        head: 'agents',
      }),
    };
  } catch (err) {
    const e = /** @type {{ message?: string, code?: string }} */ (err);
    result = { ok: false, code: e.code ?? null, message: String(e.message) };
  }
  ctx.pushWebFrame(
    id,
    JSON.stringify({
      tenant: ctx.tenant ?? null,
      providers: providers.map((/** @type {any} */ p) => p.plugin),
      result,
      secret: ctx.secret('github_token') ?? null,
    }),
    'outer',
  );
}
