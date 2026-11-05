// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, it, expect, afterEach } from 'vitest';
import { rmSync, existsSync } from 'node:fs';
import { join } from 'node:path';
import { tmpdir } from 'node:os';
import { JSDOM } from 'jsdom';
import { PluginHost } from '../src/host.js';
import { validateMessage } from '../src/protocol.js';
import { helloPanelPluginsDir, fixturePluginsDir, loadGolden } from './helpers.js';

const ENABLED = { experimental: { plugins: true } };

describe('PluginHost load + register (real workers)', () => {
  it('test_plugin_host_loads_and_registers_panel', async () => {
    const host = new PluginHost({ config: ENABLED, pluginsDir: helloPanelPluginsDir() });
    const loaded = await host.load();

    expect(loaded).toHaveLength(1);
    expect(loaded[0]!.manifest.id).toBe('hello-panel');
    expect(loaded[0]!.panels).toHaveLength(1);
    expect(loaded[0]!.panels[0]!.contributionId).toBe('hello-panel:hello');
    expect(loaded[0]!.restarts).toBe(0);
    expect(host.surfaceExposed()).toBe(true);

    // The host relays a valid `hello` that matches the shared golden exactly.
    const hello = host.helloMessage();
    expect(validateMessage(hello).valid).toBe(true);
    expect(hello).toEqual(loadGolden('hello'));

    // The panel registration matches the golden `panels/register` packet.
    const regs = host.panelRegistrations();
    expect(regs).toHaveLength(1);
    expect(validateMessage(regs[0]).valid).toBe(true);
    expect(regs[0]).toEqual(loadGolden('panels_register'));
  });
});

describe('Static frame on both surfaces (T1 producer + web render)', () => {
  it('test_static_frame_renders_on_both_surfaces', async () => {
    const host = new PluginHost({ config: ENABLED, pluginsDir: helloPanelPluginsDir() });
    await host.load();

    // --- WebUI: the produced HTML frame matches the golden and renders into a box ---
    const webMsgs = host.webFrameMessages();
    expect(webMsgs).toHaveLength(1);
    expect(webMsgs[0]).toEqual(loadGolden('panel_web_frame'));
    expect(validateMessage(webMsgs[0]).valid).toBe(true);

    const html = (webMsgs[0]!.params as { html: string }).html;
    const dom = new JSDOM('<!doctype html><div id="box"></div>');
    const box = dom.window.document.getElementById('box')!;
    // X0 static frame: place the fragment into the contribution box (live morph is X1).
    box.innerHTML = html;
    expect(box.querySelector('h2')!.textContent).toBe('Hello, Panel!');
    expect(box.querySelector('p')!.textContent).toBe('tick 0');
    // Serialized DOM snapshot of the box content.
    expect(box.innerHTML).toBe(
      '<div class="hello-panel"><h2>Hello, Panel!</h2><p>tick 0</p></div>',
    );

    // --- TUI: the produced ANSI frame matches the golden (VT compositing into a
    // ratatui Rect is verified on the Rust consumer side). ---
    const tuiMsgs = host.tuiFrameMessages();
    expect(tuiMsgs).toHaveLength(1);
    expect(tuiMsgs[0]).toEqual(loadGolden('panel_tui_frame'));
    expect(validateMessage(tuiMsgs[0]).valid).toBe(true);
    const ESC = String.fromCharCode(27);
    expect((tuiMsgs[0]!.params as { ansi: string }).ansi).toBe(`${ESC}[1mHello${ESC}[0m Panel`);
  });
});

describe('Unknown protocol fields preserved', () => {
  it('test_unknown_protocol_fields_preserved', async () => {
    // A newer-minor `hello` packet: schema accepts it and unknown fields survive.
    const newer = loadGolden('hello_newer_minor');
    expect(validateMessage(newer).valid).toBe(true);
    const params = newer.params as Record<string, any>;
    expect(params.capabilitiesNegotiation).toBeDefined();
    expect(params.plugins[0].futureField).toBeDefined();

    // The host itself preserves unknown manifest fields when relaying `hello`:
    // load a plugin whose ah-plugin.json carries a field this host predates.
    const host = new PluginHost({
      config: ENABLED,
      pluginsDir: fixturePluginsDir('plugins-newer'),
    });
    const loaded = await host.load();
    expect(loaded).toHaveLength(1);

    const relayed = host.helloMessage().params as { plugins: Array<Record<string, unknown>> };
    const manifest = relayed.plugins[0]!;
    expect(manifest.futureManifestField).toEqual({
      nested: ['unknown', 'to', 'an', 'older', 'host'],
    });
    // The host-only `main` field is stripped, but everything else is verbatim.
    expect(manifest.main).toBeUndefined();
    expect(validateMessage(host.helloMessage()).valid).toBe(true);
  });
});

describe('Disabled without the experimental.plugins flag', () => {
  it('test_plugin_disabled_without_flag', async () => {
    let spawned = 0;
    const host = new PluginHost({
      config: { experimental: { plugins: false } },
      pluginsDir: helloPanelPluginsDir(),
      workerFactory: () => {
        spawned += 1;
        throw new Error('worker must not be spawned when disabled');
      },
    });

    expect(host.enabled()).toBe(false);
    expect(host.discover()).toEqual([]);
    const loaded = await host.load();
    expect(loaded).toEqual([]);
    expect(spawned).toBe(0);
    expect(host.surfaceExposed()).toBe(false);
    expect(host.helloMessage().params).toEqual({ protocol: '1', plugins: [] });
    expect(host.webFrameMessages()).toEqual([]);
    expect(host.tuiFrameMessages()).toEqual([]);

    // Flag entirely absent behaves the same as explicitly false.
    const host2 = new PluginHost({ pluginsDir: helloPanelPluginsDir() });
    expect(host2.enabled()).toBe(false);
    expect(await host2.load()).toEqual([]);
  });
});

describe('Worker crash supervision (real workers)', () => {
  let counterFile: string;

  afterEach(() => {
    delete process.env.FLAKY_COUNTER_FILE;
    delete process.env.FLAKY_CRASH_TIMES;
    if (counterFile && existsSync(counterFile)) rmSync(counterFile);
  });

  it('test_plugin_worker_crash_restarts_with_backoff', async () => {
    counterFile = join(tmpdir(), `ah-flaky-${process.pid}-${Date.now()}.txt`);
    process.env.FLAKY_COUNTER_FILE = counterFile;
    process.env.FLAKY_CRASH_TIMES = '2';

    const host = new PluginHost({
      config: ENABLED,
      pluginsDir: fixturePluginsDir('plugins-crashy'),
      backoffBaseMs: 1,
      sleep: () => Promise.resolve(), // deterministic: no real delay
    });

    const loaded = await host.load();
    expect(loaded).toHaveLength(1);
    // Crashed twice, then recovered on the 3rd attempt.
    expect(loaded[0]!.restarts).toBe(2);
    expect(loaded[0]!.panels[0]!.contributionId).toBe('flaky:flaky');
  });
});
