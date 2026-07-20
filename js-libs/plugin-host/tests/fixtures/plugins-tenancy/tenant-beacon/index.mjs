// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A per-tenant "beacon" plugin (X9b-2 verification). Every contribution is
// tenant-scope (the default), so the host runs this once PER enabled tenant, in a
// worker bound to that tenant. It emits a heartbeat web frame + an inbox item that
// name the tenant, so a live SSE subscriber can prove that a plugin enabled for
// tenant A streams ONLY on tenant A's feed — never tenant B's.

export async function activate(ctx) {
  const tenant = ctx.tenant ?? 'unknown';
  let seq = 0;

  const render = () => {
    ctx.pushWebFrame(
      'tenant-beacon:beacon',
      `<section data-ah-panel="beacon">` +
        `<h3>Tenant Beacon</h3>` +
        `<p class="tenant">tenant: ${tenant}</p>` +
        `<p class="seq">seq: ${seq}</p>` +
        `</section>`,
      'outer',
    );
  };

  // An actionable inbox item, tenant-named, so per-tenant inbox isolation is
  // observable on the /plugin/inbox SSE route too.
  ctx.upsertInbox('tenant-beacon:hello', {
    id: `beacon-${tenant}`,
    kind: 'pr.review-requested',
    title: `Beacon for ${tenant}`,
    urgency: 'high',
    state: 'pending',
    actions: [{ id: 'open', label: 'Open', kind: 'open' }],
    ts: 0,
  });

  render();

  // A steady heartbeat so liveness (and, after a disable+reload, its ABSENCE) is
  // observable on the live stream. `unref` lets the worker terminate cleanly on
  // host shutdown/reload.
  const timer = setInterval(() => {
    seq += 1;
    render();
  }, 120);
  if (typeof timer.unref === 'function') timer.unref();

  ctx.onEvent(() => {});
}
