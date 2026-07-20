// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

/**
 * The Plugin Host **serve** mode (Plugin-Framework X8a): the long-lived child
 * process a DEPLOYED `ah-rest-server` spawns and supervises so the production
 * server can auto-feed live plugin frames without any test pushing.
 *
 * The server owns the pipe: this process speaks the versioned Plugin Protocol as
 * newline-delimited JSON (NDJSON) over **stdio** — the simplest supervised-child
 * transport. It:
 *
 *   - loads the configured plugin set from `AH_PLUGIN_HOST_PLUGINS_DIR` and runs
 *     each plugin in its own real `worker_thread` (reusing {@link LiveServiceHost}:
 *     providers + a consumer composed ONLY through the host broker), and
 *   - STREAMS each live artifact to the parent on **stdout**, one JSON
 *     `{ method, params }` envelope per line:
 *       * `panel/web/frame`  — a `PanelWebFrameParams` HTML frame,
 *       * `inbox/upsert` / `inbox/retract` — actionable inbox items,
 *       * `activity/item`    — a (commercial-tier) activity item, and
 *   - applies inbound `contribution/event` envelopes read from **stdin**,
 *     forwarding each to the still-live consumer worker (the LiveView round-trip).
 *
 * Plugin code runs ONLY here (in the host / its workers), never in the parent or
 * the browser — the server receives host-mediated protocol messages and relays
 * them onto its SSE fan-out. The whole thing is inert unless the server's
 * `experimental.plugins` gate is on (the server never spawns this otherwise).
 */

import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs';
import { createInterface } from 'node:readline';
import { join } from 'node:path';
import { CapabilityBroker } from './capabilities.js';
import { deploymentAdmitsPlugin } from './extension-points.js';
import type { PluginManifest } from './host.js';
import { LiveServiceHost, type CollectedFrame } from './live-services.js';
import type { ContributionEvent } from './plugin-api.js';
import { parseConsumes, parseProvides } from './services.js';

const TENANT = 't1';

/** Emit one Plugin Protocol envelope to the parent as an NDJSON line on stdout. */
function emit(method: string, params: unknown): void {
  process.stdout.write(`${JSON.stringify({ method, params })}\n`);
}

/** Log to stderr — never stdout, which is the protocol channel. */
function logErr(msg: string): void {
  process.stderr.write(`[plugin-host serve] ${msg}\n`);
}

interface Discovered {
  id: string;
  dir: string;
  manifest: Record<string, unknown>;
  provides: boolean;
  consumes: boolean;
}

/** Discover plugin packages (a subdir with an `ah-plugin.json`) in `dir`. */
function discover(dir: string): Discovered[] {
  const out: Discovered[] = [];
  for (const entry of readdirSync(dir)) {
    const pdir = join(dir, entry);
    if (!statSync(pdir).isDirectory()) continue;
    const manifestPath = join(pdir, 'ah-plugin.json');
    if (!existsSync(manifestPath)) continue;
    const manifest = JSON.parse(readFileSync(manifestPath, 'utf8')) as Record<string, unknown>;
    out.push({
      id: String(manifest['id']),
      dir: pdir,
      manifest,
      provides: parseProvides(manifest).length > 0,
      consumes: parseConsumes(manifest).length > 0,
    });
  }
  out.sort((a, b) => a.id.localeCompare(b.id));
  return out;
}

async function main(): Promise<void> {
  const pluginsDir = process.env['AH_PLUGIN_HOST_PLUGINS_DIR'];
  if (!pluginsDir || !existsSync(pluginsDir)) {
    logErr(`AH_PLUGIN_HOST_PLUGINS_DIR is not set or does not exist: ${pluginsDir ?? '(unset)'}`);
    process.exit(1);
  }
  const commercial = process.env['AH_PLUGIN_COMMERCIAL'] === '1';
  const deployment: 'oss' | 'commercial' = commercial ? 'commercial' : 'oss';

  const discovered = discover(pluginsDir);
  if (discovered.length === 0) {
    logErr(`no plugin packages found under ${pluginsDir}`);
  }

  // Tier gate (X3): drop commercial-tier plugins on an OSS deployment BEFORE any
  // worker is spawned — a commercial plugin (one targeting the `activity-feed`
  // point) is never loaded, fetched, or rendered on OSS. On the commercial
  // platform every discovered plugin is admitted. This mirrors the frozen
  // `ah_plugin_protocol::extensions` tier catalog.
  const admitted = discovered.filter(d => {
    const ok = deploymentAdmitsPlugin(deployment, d.manifest as unknown as PluginManifest);
    if (!ok) logErr(`tier-gated: dropping commercial plugin ${d.id} on OSS deployment`);
    return ok;
  });

  // Install every discovered plugin for the tenant + wire a placeholder value for
  // each secret its manifest declares. Provider workers authenticate their
  // (recorded-fixture) calls with a token injected ONLY into their own worker; the
  // consumer worker receives none, so credential ownership holds across threads.
  const caps = new CapabilityBroker();
  const host = new LiveServiceHost({
    caps,
    onConsumerFrame: (_pluginId, frame: CollectedFrame) => {
      emit('panel/web/frame', {
        contributionId: frame.contributionId,
        viewer: 'fixed-viewer',
        html: frame.html ?? '',
        morph: 'outer',
      });
    },
    onConsumerTuiFrame: (_pluginId, frame: CollectedFrame) => {
      // The X8b TUI auto-feed: stream the ANSI panel frame up to the server so the
      // ah-tui dashboard composites it through the frozen VT compositor.
      emit('panel/tui/frame', {
        contributionId: frame.contributionId,
        viewer: 'fixed-viewer',
        ansi: frame.ansi ?? '',
      });
    },
    onConsumerSlotFrame: (_pluginId, slot) => {
      // The X8b host-managed status-bar slot: stream the tiny typed slot frame up
      // to the server; the consuming surface places + clamps it.
      emit('slot/frame', {
        contributionId: slot.contributionId,
        location: slot.location,
        ...(slot.web !== undefined ? { web: slot.web } : {}),
        ...(slot.tui !== undefined ? { tui: slot.tui } : {}),
        box: slot.box,
      });
    },
    onConsumerInbox: (_pluginId, up) => {
      emit('inbox/upsert', { contributionId: up.contributionId, item: up.item });
    },
    onConsumerInboxRetract: (_pluginId, r) => {
      emit('inbox/retract', { contributionId: r.contributionId, itemId: r.itemId });
    },
    onConsumerActivity: (_pluginId, a) => {
      // The commercial-tier activity feed. On OSS the host never loads a
      // commercial plugin so this never fires; the parent additionally gates the
      // activity route on the commercial tier.
      if (commercial) {
        emit('activity/item', { contributionId: a.contributionId, item: a.item });
      }
    },
  });

  for (const d of admitted) {
    const capabilities = (d.manifest['capabilities'] as unknown) ?? {};
    caps.installFromManifest(TENANT, d.id, capabilities);
    const secrets = (capabilities as { secrets?: unknown }).secrets;
    if (Array.isArray(secrets)) {
      for (const name of secrets) {
        if (typeof name === 'string') host.setSecret(TENANT, name, `${name}_provider_only_secret`);
      }
    }
  }

  // Providers first so a consumer resolving providers mid-activation sees them.
  const providers = admitted.filter(d => d.provides);
  // Every non-provider plugin runs as a consumer-role worker — including a
  // standalone contributor (e.g. a commercial `work-activity` plugin) that only
  // pushes activity/inbox items and consumes no service. For fixtures where every
  // non-provider also consumes a service this set is identical to before.
  const consumers = admitted.filter(d => !d.provides);
  for (const p of providers) {
    try {
      await host.startProvider(p.dir, TENANT);
    } catch (err) {
      logErr(`provider ${p.id} failed to start: ${String(err)}`);
    }
  }
  const consumerIds: string[] = [];
  for (const c of consumers) {
    try {
      await host.startConsumer(c.dir, TENANT);
      consumerIds.push(c.id);
    } catch (err) {
      logErr(`consumer ${c.id} failed to start: ${String(err)}`);
    }
  }

  // Announce readiness AFTER activation, so the parent knows the initial frame /
  // inbox / activity state has been streamed.
  emit('ready', { plugins: admitted.map(d => d.id), consumers: consumerIds });

  // Inbound `contribution/event`s from the parent (the LiveView round-trip): route
  // each to the consumer named by the contribution id's `{pluginId}:...` prefix.
  const rl = createInterface({ input: process.stdin });
  rl.on('line', (line: string) => {
    const trimmed = line.trim();
    if (!trimmed) return;
    let msg: { method?: string; params?: Record<string, unknown> };
    try {
      msg = JSON.parse(trimmed) as { method?: string; params?: Record<string, unknown> };
    } catch {
      return;
    }
    if (
      (msg.method !== 'contribution/event' && msg.method !== 'contribution/resize') ||
      !msg.params
    ) {
      return;
    }
    const p = msg.params;
    const contributionId =
      typeof p['contributionId'] === 'string' ? p['contributionId'] : undefined;
    if (!contributionId) return;
    const pluginId = contributionId.includes(':')
      ? contributionId.slice(0, contributionId.indexOf(':'))
      : contributionId;
    if (!consumerIds.includes(pluginId)) return;
    const surface = typeof p['surface'] === 'string' && p['surface'] === 'tui' ? 'tui' : 'web';
    let event: ContributionEvent;
    if (msg.method === 'contribution/resize') {
      // The X8b TUI resize round-trip: the plugin's panel box changed size. Deliver
      // it to the still-live consumer worker as a typed `resize` contribution event
      // carrying the new box so the plugin can re-render.
      event = {
        contributionId,
        surface,
        type: 'resize',
        value: p['box'],
      };
    } else {
      const ev = (p['event'] as Record<string, unknown> | undefined) ?? p;
      event = {
        contributionId,
        surface,
        type: typeof ev['type'] === 'string' ? (ev['type'] as string) : 'action',
        ...(typeof ev['name'] === 'string' ? { name: ev['name'] as string } : {}),
        ...(ev['value'] !== undefined ? { value: ev['value'] } : {}),
      };
    }
    try {
      host.sendConsumerEvent(pluginId, event);
    } catch (err) {
      logErr(`event routing to ${pluginId} failed: ${String(err)}`);
    }
  });

  const shutdown = async (): Promise<void> => {
    rl.close();
    await host.shutdown();
    process.exit(0);
  };
  process.on('SIGTERM', () => void shutdown());
  process.on('SIGINT', () => void shutdown());
}

main().catch(err => {
  logErr(`fatal: ${String(err)}`);
  process.exit(1);
});
