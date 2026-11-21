// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * box-probe — a fixture plugin for the TUI box tests (PF-AREQ3,
 * specs/Plugin-Framework.md § Box size): `tests/box-size.test.ts` and
 * `crates/ah-tui/tests/tui_dashboard_pty_plugin_box_size.rs`.
 *
 * Its TUI frame says which box it renders for: its `minSize` until the host
 * tells it a box (`box 40x3 minSize`), then the last box it was told
 * (`box 118x6 told`). Each frame also names this host generation (a token
 * drawn when the module loads, so a restarted host has a new one) and counts
 * the frames since `activate`, so a test can tell a fresh generation's frames
 * from a previous one's.
 */

const GENERATION = Math.random().toString(36).slice(2, 8);

export async function activate(ctx) {
  const id = ctx.registerPanel({ id: 'box', title: 'Box probe', minSize: { w: 40, h: 3 } });
  let frames = 0;
  const show = (box, how) => {
    frames += 1;
    ctx.pushTuiFrame(id, `box ${box.w}x${box.h} ${how} gen ${GENERATION} frame ${frames}`);
  };
  ctx.onEvent(event => {
    const box = event && event.type === 'resize' ? event.value : undefined;
    if (box && typeof box.w === 'number' && typeof box.h === 'number') show(box, 'told');
  });
  show({ w: 40, h: 3 }, 'minSize');
}
