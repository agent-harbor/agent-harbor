// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

// A fixture Extension plugin for the session viewer's status row
// (`specs/Session-Viewer-Status-Bar.md` § Contributed widgets): it fills its
// `session-viewer.status-bar` slot `ci` with `slot/upsert` (Plugin Protocol
// 1.1) and opens its `ci-detail` panel from the widget's click.
//
// Its forms differ in width (22, 6 and 2 columns), so a narrowing row shows
// each in turn before the widget drops. The widest form carries escape
// sequences, which the host must strip. Events drive it deterministically:
//
// - `advance`: the run finishes, and the widget's text changes;
// - `burst`: six updates in a row, of which the host applies four;
// - `hide`: the widget hides (it takes no space);
// - a `resize` of the panel: the panel renders for its new box.
//
// Per viewer (protocol 1.4, specs/Plugin-Framework.md § Per-viewer slot
// content): an `open` of the widget answers that viewer alone with
// `CI <session> <view>`, naming the session and the view it was told, so a
// test can see whose content each viewer draws; a `close` forgets the viewer.
// Two more actions probe the host's guard on addressed content:
//
// - `address-stranger`: content addressed to a viewer that never opened the
//   widget;
// - `address-everyone-seen`: `CI again <viewer>` to every viewer it was ever
//   told of, closed ones included.
//
// The intents layer (protocol 1.5, specs/Intents.md § A status row widget's
// `intent` action):
//
// - `intent-action`: each open viewer's widget reads `cost <session>` and its
//   click sends the intent `agent-harbor://session/<session>/popup/cost`.

export async function activate(ctx) {
  let passed = 3;
  let running = 1;
  let box = { w: 0, h: 0 };

  const upsert = forms =>
    ctx.upsertSlot('ci', {
      visible: true,
      forms,
      action: { kind: 'panel', panel: 'ci-detail' },
    });

  const renderWidget = () =>
    upsert([
      {
        // An escape sequence and a bell the host strips: 22 columns shown.
        text: `\u001b[32mCI ${passed} passed, ${running} running\u0007`,
        style: 'success',
      },
      { text: `CI ${passed}/${passed + running}`, style: 'success' },
      { text: 'CI' },
    ]);

  const renderPanel = () =>
    ctx.pushTuiFrame(
      'ci-status:ci-detail',
      `\u001b[1mCI runs\u001b[0m\r\n` +
        `passed: ${passed}  running: ${running}\r\n` +
        `box: ${box.w}x${box.h}`,
    );

  ctx.registerPanel({ id: 'ci-detail', title: 'CI', minSize: { w: 30, h: 4 } });
  renderWidget();
  renderPanel();

  const viewers = new Map();
  const everSeen = new Set();
  const upsertFor = viewer => {
    const { session, view } = viewers.get(viewer);
    ctx.upsertSlot('ci', {
      viewer,
      visible: true,
      forms: [{ text: `CI ${session} ${view}`, style: 'success' }, { text: 'CI' }],
      action: { kind: 'panel', panel: 'ci-detail' },
    });
  };

  ctx.onEvent(event => {
    if (event.type === 'open' && event.value) {
      const { viewer, session, view } = event.value;
      viewers.set(viewer, { session, view });
      everSeen.add(viewer);
      upsertFor(viewer);
      return;
    }
    if (event.type === 'close' && event.value) {
      viewers.delete(event.value.viewer);
      return;
    }
    if (event.type === 'resize' && event.value) {
      box = { w: event.value.w, h: event.value.h };
      renderPanel();
      return;
    }
    if (event.type !== 'action') return;
    if (event.name === 'advance') {
      passed += running;
      running = 0;
      renderWidget();
      renderPanel();
    } else if (event.name === 'burst') {
      for (let n = 1; n <= 6; n += 1) {
        upsert([{ text: `burst ${n}` }]);
      }
    } else if (event.name === 'address-stranger') {
      ctx.upsertSlot('ci', {
        viewer: 'v-stranger',
        visible: true,
        forms: [{ text: 'CI stranger' }],
      });
    } else if (event.name === 'address-everyone-seen') {
      for (const viewer of everSeen) {
        ctx.upsertSlot('ci', { viewer, visible: true, forms: [{ text: `CI again ${viewer}` }] });
      }
    } else if (event.name === 'intent-action') {
      for (const [viewer, { session }] of viewers) {
        ctx.upsertSlot('ci', {
          viewer,
          visible: true,
          forms: [{ text: `cost ${session}` }],
          action: { kind: 'intent', url: `agent-harbor://session/${session}/popup/cost` },
        });
      }
    } else if (event.name === 'hide') {
      ctx.upsertSlot('ci', { visible: false, forms: [{ text: 'CI' }] });
    }
  });
}
