// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * X1 — the AH mini-LiveView client runtime (headless jsdom):
 * - a streamed HTML update morphs in place, preserving focus/selection/scroll;
 * - a `data-ah-action` click forwards a `contribution/event` and a new frame
 *   morphs in — with NO plugin script executed in the page;
 * - a golden `panel/web/frame` morphs to the expected serialized DOM snapshot.
 */

import { describe, it, expect } from 'vitest';
import { JSDOM } from 'jsdom';
import { PluginHost } from '../src/host.js';
import { LiveSession, type DeliveredFrame } from '../src/live-host.js';
import { defaultLiveWorkerFactory } from '../src/live-host.js';
import { createRuntime, sanitizeFragment, type RuntimeEvent } from '../src/client-runtime.js';
import { fixturePluginsDir, loadGolden } from './helpers.js';

const CLOCK = {
  nowMs: Date.parse('2026-07-17T10:00:00Z'),
  nowIso: '2026-07-17T10:00:00Z',
  seed: 0,
};

function setupDom(): {
  document: Document;
  root: HTMLElement;
  sent: RuntimeEvent[];
  runtime: ReturnType<typeof createRuntime>;
} {
  const dom = new JSDOM('<!doctype html><div id="grid"></div>', { pretendToBeVisual: true });
  const document = dom.window.document as unknown as Document;
  const root = document.getElementById('grid') as unknown as HTMLElement;
  const sent: RuntimeEvent[] = [];
  const runtime = createRuntime({ document, root, send: e => sent.push(e) });
  return { document, root, sent, runtime };
}

describe('mini-LiveView morph', () => {
  it('test_web_frame_morph_preserves_focus_and_scroll', () => {
    const { document, runtime } = setupDom();
    const cid = 'repo-stats:overview';

    // Frame 1: a box with a form input and a scrollable log.
    runtime.applyWebFrame({
      contributionId: cid,
      html:
        '<div id="root" class="panel">' +
        '<h2>Repo Stats</h2>' +
        '<p id="ticks">tick 0</p>' +
        '<input id="note" data-ah-model="note" value="kept">' +
        '<div id="log" style="overflow:auto;height:20px">a<br>b<br>c<br>d<br>e</div>' +
        '</div>',
      morph: 'outer',
    });

    const box = runtime.boxFor(cid);
    const input = box.querySelector('#note') as HTMLInputElement;
    const log = box.querySelector('#log') as HTMLElement;

    // Simulate the user: focus the field, edit it, select part of it, and scroll.
    input.focus();
    expect(document.activeElement).toBe(input);
    input.value = 'user-edited';
    input.setSelectionRange(2, 6);
    log.scrollTop = 40;

    // Remember node identities to prove the morph reuses (not recreates) them.
    const inputNodeBefore = input;
    const logNodeBefore = log;

    // Frame 2: a streamed update that changes an unrelated sibling (tick 0 -> 1)
    // while keeping the keyed input and log. The server's value attr is unchanged.
    runtime.applyWebFrame({
      contributionId: cid,
      html:
        '<div id="root" class="panel">' +
        '<h2>Repo Stats</h2>' +
        '<p id="ticks">tick 1</p>' +
        '<input id="note" data-ah-model="note" value="kept">' +
        '<div id="log" style="overflow:auto;height:20px">a<br>b<br>c<br>d<br>e</div>' +
        '</div>',
      morph: 'outer',
    });

    const inputAfter = box.querySelector('#note') as HTMLInputElement;
    const logAfter = box.querySelector('#log') as HTMLElement;

    // The sibling content updated in place...
    expect((box.querySelector('#ticks') as HTMLElement).textContent).toBe('tick 1');
    // ...but the focused input is the SAME node (reused), so focus survives...
    expect(inputAfter).toBe(inputNodeBefore);
    expect(document.activeElement).toBe(inputAfter);
    // ...its live (user-edited) value is preserved, not clobbered by the frame...
    expect(inputAfter.value).toBe('user-edited');
    // ...its selection is preserved...
    expect(inputAfter.selectionStart).toBe(2);
    expect(inputAfter.selectionEnd).toBe(6);
    // ...and the scroll container is reused, so its scroll offset survives.
    expect(logAfter).toBe(logNodeBefore);
    expect(logAfter.scrollTop).toBe(40);
  });

  it('test_panel_golden_frame_renders_to_snapshot', () => {
    // T2: a golden panel/web/frame morphs to the expected serialized DOM snapshot.
    const { runtime } = setupDom();
    const golden = loadGolden('panel_web_frame') as {
      params: { contributionId: string; html: string; morph?: 'outer' | 'inner' };
    };
    runtime.applyWebFrame({
      contributionId: golden.params.contributionId,
      html: golden.params.html,
      morph: golden.params.morph ?? 'outer',
    });
    const box = runtime.boxFor(golden.params.contributionId);
    expect(box.innerHTML).toBe(
      '<div class="hello-panel"><h2>Hello, Panel!</h2><p>tick 0</p></div>',
    );

    // A second golden frame morphs in place to the next expected snapshot.
    const golden2 = loadGolden('panel_web_frame_2') as {
      params: { contributionId: string; html: string };
    };
    const rootBefore = box.firstElementChild;
    runtime.applyWebFrame({
      contributionId: golden2.params.contributionId,
      html: golden2.params.html,
      morph: 'outer',
    });
    expect(box.querySelector('p')!.textContent).toBe('tick 1');
    // The root element was morphed in place (reused), not replaced.
    expect(box.firstElementChild).toBe(rootBefore);
  });
});

describe('script isolation', () => {
  it('sanitizes scripts and inline handlers out of incoming frames', () => {
    const { runtime, document } = setupDom();
    const win = document.defaultView as unknown as { __pluginRan?: boolean | undefined };
    win.__pluginRan = undefined;

    runtime.applyWebFrame({
      contributionId: 'x:y',
      html:
        '<div id="root">' +
        '<script>window.__pluginRan = true;</script>' +
        '<button onclick="window.__pluginRan = true">go</button>' +
        '<a href="javascript:window.__pluginRan=true">link</a>' +
        '</div>',
      morph: 'outer',
    });

    const box = runtime.boxFor('x:y');
    expect(box.querySelector('script')).toBeNull();
    expect(box.querySelector('button')!.hasAttribute('onclick')).toBe(false);
    expect(box.querySelector('a')!.getAttribute('href')).toBeNull();
    expect(win.__pluginRan).toBeUndefined();
  });

  it('sanitizeFragment is idempotent on clean markup', () => {
    const dom = new JSDOM('<!doctype html><template></template>');
    const tpl = dom.window.document.querySelector('template') as HTMLTemplateElement;
    tpl.innerHTML = '<div class="ok"><span>fine</span></div>';
    sanitizeFragment(tpl.content as unknown as DocumentFragment);
    expect(tpl.innerHTML).toBe('<div class="ok"><span>fine</span></div>');
  });
});

describe('event round-trip (real worker, no browser JS)', () => {
  it('test_event_roundtrip_rerenders_without_browser_js', async () => {
    // Wire a real live plugin worker to the client runtime through the protocol.
    const discovered = new PluginHost({
      config: { experimental: { plugins: true } },
      pluginsDir: fixturePluginsDir('plugins-live'),
    }).discover();
    expect(discovered).toHaveLength(1);

    // A fresh DOM with EXACTLY ONE runtime mounted on the root (no setupDom, which
    // would mount its own runtime and double-fire delegated events).
    const dom = new JSDOM('<!doctype html><div id="grid"></div>', { pretendToBeVisual: true });
    const document = dom.window.document as unknown as Document;
    const root = document.getElementById('grid') as unknown as HTMLElement;
    const sent: RuntimeEvent[] = [];

    // Frame plumbing: the session's frames drive the runtime; the runtime's
    // forwarded events drive the session — exactly the wire round-trip.
    let resolveFrame: (() => void) | undefined;
    const nextFrame = () => new Promise<void>(r => (resolveFrame = r));

    const frames: DeliveredFrame[] = [];
    const session = new LiveSession({
      discovered: discovered[0]!,
      clock: CLOCK,
      workerFactory: defaultLiveWorkerFactory(),
      budget: { maxFrameBytes: 64 * 1024, maxFramesPerWindow: 100, windowMs: 1000 },
      onFrame: f => {
        frames.push(f);
        if (f.html)
          runtime.applyWebFrame({
            contributionId: f.contributionId,
            html: f.html,
            morph: f.morph ?? 'outer',
          });
        resolveFrame?.();
        resolveFrame = undefined;
      },
    });

    const runtime = createRuntime({
      document,
      root,
      send: e => {
        sent.push(e);
        session.sendEvent({ ...e });
      },
    });

    await session.start();
    const cid = 'event-panel:live';
    const box = runtime.boxFor(cid);
    // Initial frame rendered by the runtime (tick 0).
    expect(box.querySelector('#ticks')!.textContent).toBe('tick 0');
    // NO plugin JS is present in the page — only HTML + declarative bindings.
    expect(box.querySelector('script')).toBeNull();

    // Click the declarative action button; the runtime forwards a contribution/event.
    const pending = nextFrame();
    const button = box.querySelector('[data-ah-action="refresh"]') as HTMLElement;
    button.click();
    // The event was forwarded over the wire (not handled in the browser).
    expect(sent).toHaveLength(1);
    expect(sent[0]).toMatchObject({
      contributionId: cid,
      surface: 'web',
      type: 'action',
      name: 'refresh',
    });

    // The plugin re-rendered in its worker and pushed a new frame that morphed in.
    await pending;
    expect(box.querySelector('#ticks')!.textContent).toBe('tick 1');
    // Still no plugin script ran in the page.
    expect(box.querySelector('script')).toBeNull();

    session.stop();
  });
});
