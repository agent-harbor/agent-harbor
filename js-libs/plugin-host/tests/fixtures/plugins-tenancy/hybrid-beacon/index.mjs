// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A hybrid shared+tenant "beacon" plugin (X9b-2 verification). It declares a
// shared-scope panel AND a tenant-scope panel, and is scope-aware: it emits the
// shared panel ONLY in the shared execution and the tenant panel ONLY in a tenant
// execution.
//
//   - Shared execution: runs ONCE (no tenant). It mints a per-execution nonce and
//     stamps it into every shared frame. The host fans that single frame to every
//     enabled tenant, so both feeds see the SAME nonce — proof of one execution.
//   - Tenant execution: runs per enabled tenant; its frame names the tenant, so
//     tenant A's tenant-tier frame never appears on tenant B's feed.

export async function activate(ctx) {
  let seq = 0;

  if (ctx.scope === 'shared') {
    // One nonce per shared execution. If the shared work had (wrongly) run once
    // per tenant, each tenant would see a DIFFERENT nonce.
    const exec = `${ctx.threadId}-${Math.floor(Math.random() * 1e9).toString(36)}`;
    const render = () => {
      ctx.pushWebFrame(
        'hybrid-beacon:shared-cache',
        `<section data-ah-panel="shared-cache">` +
          `<h3>Shared Cache</h3>` +
          `<p class="exec">exec: ${exec}</p>` +
          `<p class="seq">seq: ${seq}</p>` +
          `</section>`,
        'outer',
      );
    };
    render();
    const timer = setInterval(() => {
      seq += 1;
      render();
    }, 120);
    if (typeof timer.unref === 'function') timer.unref();
  } else {
    const tenant = ctx.tenant ?? 'unknown';
    const render = () => {
      ctx.pushWebFrame(
        'hybrid-beacon:tenant-view',
        `<section data-ah-panel="tenant-view">` +
          `<h3>Tenant View</h3>` +
          `<p class="tenant">tenant: ${tenant}</p>` +
          `<p class="seq">seq: ${seq}</p>` +
          `</section>`,
        'outer',
      );
    };
    render();
    const timer = setInterval(() => {
      seq += 1;
      render();
    }, 120);
    if (typeof timer.unref === 'function') timer.unref();
  }

  ctx.onEvent(() => {});
}
