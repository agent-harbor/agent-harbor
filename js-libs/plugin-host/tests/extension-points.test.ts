// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { describe, it, expect } from 'vitest';
import { PluginHost, type WorkerFactory } from '../src/host.js';
import {
  deploymentAdmits,
  deploymentAdmitsPlugin,
  extensionPointTier,
  isCommercialPlugin,
  isNeutralized,
  sanitizeItemText,
} from '../src/extension-points.js';
import { fixturePluginsDir } from './helpers.js';

const ENABLED = { experimental: { plugins: true } };

/** A worker-factory spy that records which plugin ids it was asked to spawn and
 *  immediately drives a minimal successful activation. */
function spyFactory(spawned: string[]): WorkerFactory {
  return ({ pluginId, onMessage }: any) => {
    spawned.push(pluginId);
    // Drive a minimal successful lifecycle asynchronously (as a real worker
    // thread would), so the host's worker handle is assigned before messages land.
    queueMicrotask(() => {
      onMessage({ type: 'registerPanel', pluginId, panel: { id: pluginId } });
      onMessage({ type: 'ready' });
    });
    return { terminate: () => undefined, postMessage: () => undefined };
  };
}

describe('extension-point tiers', () => {
  it('only activity-feed is commercial', () => {
    expect(extensionPointTier('panel')).toBe('oss');
    expect(extensionPointTier('inbox-item')).toBe('oss');
    expect(extensionPointTier('slot')).toBe('oss');
    expect(extensionPointTier('activity-feed')).toBe('commercial');
  });

  it('a plugin targeting activity-feed is a commercial plugin', () => {
    const workActivity = { id: 'wa', version: '0', contributes: { activityFeed: [{ id: 'u' }] } };
    const repoStats = { id: 'rs', version: '0', contributes: { inboxItems: [{ id: 'r' }] } };
    expect(isCommercialPlugin(workActivity)).toBe(true);
    expect(isCommercialPlugin(repoStats)).toBe(false);
    // Admission mirrors the tier: OSS refuses the commercial plugin.
    expect(deploymentAdmitsPlugin('oss', workActivity)).toBe(false);
    expect(deploymentAdmitsPlugin('commercial', workActivity)).toBe(true);
    expect(deploymentAdmitsPlugin('oss', repoStats)).toBe(true);
    expect(deploymentAdmits('oss', 'activity-feed')).toBe(false);
    expect(deploymentAdmits('commercial', 'activity-feed')).toBe(true);
  });
});

describe('tier gating at the host load boundary', () => {
  it('an OSS deployment never spawns a worker for a commercial plugin', async () => {
    const spawned: string[] = [];
    const host = new PluginHost({
      config: ENABLED,
      deployment: 'oss',
      pluginsDir: fixturePluginsDir('plugins-tiered'),
      workerFactory: spyFactory(spawned),
    });

    const loaded = await host.load();
    const ids = loaded.map(p => p.manifest.id);

    // repo-stats (OSS) loads; work-activity (commercial) is NEVER loaded/spawned.
    expect(ids).toEqual(['repo-stats']);
    expect(spawned).toEqual(['repo-stats']);
    expect(spawned).not.toContain('work-activity');
    // The commercial plugin is structurally absent from the admitted set — not
    // merely hidden after loading.
    expect(host.admitted().map(d => d.manifest.id)).toEqual(['repo-stats']);
  });

  it('a commercial platform deployment loads both', async () => {
    const spawned: string[] = [];
    const host = new PluginHost({
      config: ENABLED,
      deployment: 'commercial',
      pluginsDir: fixturePluginsDir('plugins-tiered'),
      workerFactory: spyFactory(spawned),
    });

    const loaded = await host.load();
    expect(loaded.map(p => p.manifest.id).sort()).toEqual(['repo-stats', 'work-activity']);
    expect(spawned.sort()).toEqual(['repo-stats', 'work-activity']);
  });

  it('defaults to OSS so the default product never loads commercial plugins', async () => {
    const spawned: string[] = [];
    const host = new PluginHost({
      config: ENABLED,
      pluginsDir: fixturePluginsDir('plugins-tiered'),
      workerFactory: spyFactory(spawned),
    });
    expect(host.deployment()).toBe('oss');
    await host.load();
    expect(spawned).toEqual(['repo-stats']);
  });
});

describe('host-side item sanitization', () => {
  it('neutralizes escape, control, and script content', () => {
    const hostile = '\x1b[31mperformed\x1b]0;pwn\x07 a\x00 <script>steal()</script> review';
    const out = sanitizeItemText(hostile);
    expect(out.includes('\x1b')).toBe(false);
    expect(out.includes('\x07')).toBe(false);
    expect(out.includes('\x00')).toBe(false);
    expect(out.includes('<script>')).toBe(false);
    expect(out.includes('<')).toBe(false);
    expect(out.includes('>')).toBe(false);
    expect(out.includes('performed')).toBe(true); // meaning survives
    expect(isNeutralized(out)).toBe(true);
  });

  it('hard-truncates to a character budget', () => {
    const out = sanitizeItemText('a'.repeat(100), 5);
    expect(out).toBe('aaaaa');
  });
});
