// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A tiny purpose-built consumer plugin for the Plugin-Framework X8c end-to-end
// install-activation test. It is NOT part of the base X5 plugin set, so its panel
// + inbox content is absent from the live feed until the extra bundling it is
// installed into the running host's plugins dir and the host is reloaded.
//
// It declares `consumes: forge.provider` purely so the host categorises it as a
// consumer worker (and starts it); it does not actually invoke any provider — its
// job is only to emit a UNIQUELY identifiable panel + inbox so the test can prove
// the running host picked up the freshly-installed plugin.

const MARKER = 'X8C_LIVE_MARKER';

export async function activate(ctx) {
  ctx.pushWebFrame(
    'x8c-live:panel',
    `<section data-ah-panel="panel">` +
      `<h3>X8C Live Panel</h3>` +
      `<p class="marker">${MARKER}</p>` +
      `</section>`,
    'outer',
  );
  ctx.pushTuiFrame('x8c-live:panel', `\u001b[1mX8C Live Panel\u001b[0m\r\n${MARKER}`);
  ctx.upsertInbox('x8c-live:live', {
    id: 'x8c-live-1',
    kind: 'x8c.live',
    title: `${MARKER} inbox item`,
    urgency: 'high',
    state: 'pending',
    actions: [{ id: 'open', label: 'Open', kind: 'open' }],
    ts: 0,
  });
}
