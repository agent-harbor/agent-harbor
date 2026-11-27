/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — the OSS Marketplace FRAMEWORK (browse / install / manage). This is the
 * always-rendered, OSS-available surface of the unified Extras model: it browses
 * the offered catalog (`GET /api/v1/marketplace/extras`), reloads it through the
 * admin-gated general config reload (`POST /api/v1/config/reload` with the
 * `marketplace` subsystem, EX15), and installs an Extra in-product over the ONE
 * install path — `POST /api/v1/extras` lands both the Extra's agent pieces AND
 * its `[[ui_plugins]]`, then `PUT /api/v1/extras/defaults` records enablement by
 * adding it to a scope's enabled set. The install reflects in the effective
 * default set (`GET /api/v1/extras`).
 *
 * Only the paid-purchase / entitlement flow and multi-tenant admin are commercial
 * (rendered by the `MarketplacePage` behind `PlatformOnly`); everything here is
 * OSS. See `specs/Extras-Marketplace-WebUI.md`.
 */

import { createResource, createSignal, For, Show } from 'solid-js';
import {
  apiClient,
  type MarketplaceExtraSummary,
  type ExtrasListResponse,
  type ExtraOptionsScope,
} from '~/lib/api';

/** The scopes an install can record enablement at (EX11 fragment tiers). */
const INSTALL_SCOPES: ExtraOptionsScope[] = ['org', 'team', 'workspace', 'repo'];

/** A one-line summary of the Extra's landed pieces, split agent vs UI. */
function pieceSummary(extra: MarketplaceExtraSummary): {
  agent: string[];
  ui: string[];
} {
  const agent: string[] = [];
  if ((extra.skills?.length ?? 0) > 0) agent.push(`${extra.skills!.length} skill(s)`);
  if ((extra.mcpServers?.length ?? 0) > 0) agent.push(`${extra.mcpServers!.length} MCP server(s)`);
  if ((extra.plugins?.length ?? 0) > 0) agent.push(`${extra.plugins!.length} plugin(s)`);
  const ui = extra.uiPlugins ?? [];
  return { agent, ui };
}

/** The Extras calls the framework makes. */
export type MarketplaceApi = Pick<
  typeof apiClient,
  'browseMarketplace' | 'listExtras' | 'addExtra' | 'setExtraDefaults' | 'reloadConfig'
>;

export function MarketplaceFramework(props: { api?: MarketplaceApi } = {}) {
  const api: MarketplaceApi = props.api ?? apiClient;
  const [catalog, { mutate: mutateCatalog, refetch: refetchCatalog }] = createResource(() =>
    api.browseMarketplace(),
  );
  const [effective, { refetch: refetchEffective }] = createResource<ExtrasListResponse>(() =>
    api.listExtras(),
  );
  const [scope, setScope] = createSignal<ExtraOptionsScope>('org');
  const [busy, setBusy] = createSignal<string | null>(null);
  const [reloading, setReloading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [installed, setInstalled] = createSignal<string[]>([]);

  const isInEffective = (name: string) =>
    (effective()?.default ?? []).includes(name) || installed().includes(name);

  /** The unified in-product install: land the artifacts (agent pieces AND its
   *  `[[ui_plugins]]`) then record enablement at the chosen scope. */
  const handleInstall = async (extra: MarketplaceExtraSummary) => {
    if (busy()) return;
    setBusy(extra.name);
    setError(null);
    try {
      // One install path — POST /api/v1/extras lands agent pieces + [[ui_plugins]].
      await api.addExtra({ name: extra.name });
      // Enablement is recorded by adding the Extra to the scope's enabled set.
      await api.setExtraDefaults({
        scope: scope(),
        add: [{ name: extra.name }],
      });
      setInstalled(prev => (prev.includes(extra.name) ? prev : [...prev, extra.name]));
      await refetchEffective();
    } catch (err) {
      setError(err instanceof Error ? err.message : `Failed to install ${extra.name}`);
    } finally {
      setBusy(null);
    }
  };

  /** Admin-gated general config reload, marketplace subsystem (EX15): re-scan the
   *  offered catalog and reflect the refreshed set in browse. */
  const handleReload = async () => {
    if (reloading()) return;
    setReloading(true);
    setError(null);
    try {
      const result = await api.reloadConfig({ subsystems: ['marketplace'] });
      const market = result.subsystems.marketplace;
      if (market) {
        // Reflect the reloaded offered catalog in browse (EX15 → the browse
        // surface reflects a config reload's marketplace subsystem).
        mutateCatalog(prev => ({
          registry: prev?.registry ?? '',
          extras: market.catalog.map(entry => {
            const existing = prev?.extras?.find(e => e.name === entry.name);
            return (
              existing ?? {
                name: entry.name,
                latestVersion: entry.version,
                publisherId: '',
                description: '',
                privileged: false,
                contentAddress: '',
                title: entry.title ?? entry.name,
              }
            );
          }),
        }));
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : 'Reload failed');
    } finally {
      setReloading(false);
    }
  };

  return (
    <div class="mx-auto max-w-5xl space-y-6 px-4 py-6" data-testid="marketplace-framework">
      <div class="flex items-center justify-between">
        <div>
          <h1 class="text-xl font-semibold text-heading">Marketplace</h1>
          <p class="mt-1 text-sm text-secondary">
            Browse the offered catalog and install an Extra in-product. Installing lands the Extra's
            agent pieces and its workspace UI surfaces under the one install path.
          </p>
        </div>
        <div class="flex items-center gap-2">
          <label class="text-xs text-secondary" for="mp-scope">
            Enable at
          </label>
          <select
            id="mp-scope"
            aria-label="Install scope"
            value={scope()}
            onChange={event => setScope(event.currentTarget.value as ExtraOptionsScope)}
            class="rounded-lg border border-bdr bg-surface-hover px-2 py-1.5 text-sm text-primary"
          >
            <For each={INSTALL_SCOPES}>{s => <option value={s}>{s}</option>}</For>
          </select>
          <button
            type="button"
            disabled={reloading()}
            onClick={() => void handleReload()}
            class="rounded-lg border border-bdr px-3 py-1.5 text-sm text-secondary transition-colors hover:border-brand/50 hover:text-brand disabled:opacity-50"
          >
            {reloading() ? 'Reloading…' : 'Reload catalog'}
          </button>
        </div>
      </div>

      <Show when={error()}>
        <div
          role="alert"
          class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-sm text-danger"
        >
          {error()}
        </div>
      </Show>

      <Show
        when={!catalog.loading}
        fallback={<p class="text-sm text-secondary">Loading catalog…</p>}
      >
        <Show
          when={!catalog.error}
          fallback={
            <div
              role="alert"
              class="flex items-center gap-3 text-sm text-status-error-text"
              data-testid="marketplace-catalog-error"
            >
              <span>
                The catalog could not be read:{' '}
                {catalog.error instanceof Error ? catalog.error.message : String(catalog.error)}
              </span>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => void refetchCatalog()}
              >
                Retry
              </button>
            </div>
          }
        >
          <Show
            when={(catalog()?.extras?.length ?? 0) > 0}
            fallback={<p class="text-sm text-secondary">No Extras offered.</p>}
          >
            <div class="space-y-3" data-testid="marketplace-catalog">
              <For each={catalog()?.extras ?? []}>
                {extra => {
                  const pieces = pieceSummary(extra);
                  return (
                    <div class="rounded-xl border border-default bg-surface-overlay p-4">
                      <div class="flex items-start justify-between gap-4">
                        <div>
                          <div class="flex items-center gap-2">
                            <p class="text-sm font-medium text-heading">
                              {extra.title ?? extra.name}
                            </p>
                            <span class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-secondary">
                              v{extra.latestVersion}
                            </span>
                            <Show when={extra.privileged}>
                              <span class="rounded-full bg-warning/20 px-2 py-0.5 text-xs text-warning">
                                privileged
                              </span>
                            </Show>
                          </div>
                          <p class="mt-1 text-xs text-secondary">{extra.description}</p>
                          <div
                            class="mt-2 flex flex-wrap gap-1.5"
                            data-testid={`pieces-${extra.name}`}
                          >
                            <For each={pieces.agent}>
                              {p => (
                                <span class="rounded bg-brand/15 px-1.5 py-0.5 text-[11px] text-brand">
                                  {p}
                                </span>
                              )}
                            </For>
                            <For each={pieces.ui}>
                              {p => (
                                <span
                                  class="rounded bg-accent/15 px-1.5 py-0.5 text-[11px] text-accent"
                                  data-testid={`ui-plugin-${extra.name}`}
                                >
                                  ui: {p}
                                </span>
                              )}
                            </For>
                          </div>
                        </div>
                        <div class="shrink-0">
                          <Show
                            when={!isInEffective(extra.name)}
                            fallback={
                              <span
                                class="rounded-full bg-brand/20 px-3 py-1 text-xs text-brand"
                                data-testid={`installed-${extra.name}`}
                              >
                                installed
                              </span>
                            }
                          >
                            <button
                              type="button"
                              disabled={busy() === extra.name}
                              onClick={() => void handleInstall(extra)}
                              aria-label={`Install ${extra.name}`}
                              class="rounded-lg border border-brand/50 bg-brand/20 px-4 py-1.5 text-sm font-medium text-brand transition-colors hover:bg-brand/30 disabled:opacity-50"
                            >
                              {busy() === extra.name ? 'Installing…' : 'Install'}
                            </button>
                          </Show>
                        </div>
                      </div>
                    </div>
                  );
                }}
              </For>
            </div>
          </Show>
        </Show>
      </Show>

      <div class="rounded-xl border border-default bg-surface-overlay p-4">
        <h2 class="text-sm font-semibold text-heading">Effective default Extras</h2>
        <p class="mt-1 text-xs text-secondary">The layered enabled set installs reflect into.</p>
        <div class="mt-2 flex flex-wrap gap-1.5" data-testid="effective-set">
          <For
            each={effective()?.default ?? []}
            fallback={<span class="text-xs text-secondary">None</span>}
          >
            {name => (
              <span class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-primary">
                {name}
              </span>
            )}
          </For>
        </div>
      </div>
    </div>
  );
}
