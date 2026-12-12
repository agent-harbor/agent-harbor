/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * EX17 — the OSS Marketplace FRAMEWORK (browse / install / manage). This is the
 * always-rendered, OSS-available surface of the unified Extensions model: it browses
 * the offered catalog (`GET /api/v1/marketplace/extensions`), reloads it through the
 * admin-gated general config reload (`POST /api/v1/config/reload` with the
 * `marketplace` subsystem, EX15), and installs an Extension in-product over the
 * ONE install path: Install fetches what each part requests
 * (`POST /api/v1/extensions/install/plan`) and shows the approval screen
 * (`ExtensionGrants`, intent forms included); the approved install
 * (`POST /api/v1/extensions/install`) verifies the Extension, records its
 * install and the approvals in the organization's owner grants record and
 * stages its `[[ui_plugins]]` into the plugin host; then
 * `PUT /api/v1/extensions/defaults` records enablement at the chosen scope. An
 * installed Extension's Grants button opens the same screen over its grants
 * (`/api/v1/extensions/{name}/grants`): approve, deny, revoke one grant.
 *
 * Only the paid-purchase / entitlement flow and multi-tenant admin are commercial
 * (rendered by the `MarketplacePage` behind `PlatformOnly`); everything here is
 * OSS. See `specs/Extensions-Marketplace-WebUI.md`.
 */

import { createResource, createSignal, For, Show } from 'solid-js';
import { format, t, tn, type Msg } from '@agent-harbor/webui-shared/l10n';
import {
  apiClient,
  type CapabilityAccessDocument,
  type ExtensionGrantsResponse,
  type ExtensionInstallPlanResponse,
  type ExtensionPartApproval,
  type ExtensionPartType,
  type MarketplaceExtensionSummary,
  type ExtensionsListResponse,
  type ExtensionOptionsScope,
} from '~/lib/api';
import { ExtensionGrants } from './ExtensionGrants';

/** The scopes an install can record enablement at (EX11 fragment tiers). */
const INSTALL_SCOPES: ExtensionOptionsScope[] = ['org', 'team', 'workspace', 'repo'];

/** The install scopes' words. */
const INSTALL_SCOPE_LABEL: Record<ExtensionOptionsScope, Msg> = {
  org: t({ comment: 'A scope an Extension is enabled at: the organization.' })`organization`,
  team: t({ comment: 'A scope an Extension is enabled at.' })`team`,
  workspace: t({ comment: 'A scope an Extension is enabled at.' })`workspace`,
  repo: t({ comment: 'A scope an Extension is enabled at: a repository.' })`repository`,
};

const skillCount = (count: number) => format(tn('{$count} skill', '{$count} skills', { count }));
const mcpServerCount = (count: number) =>
  format(tn('{$count} MCP server', '{$count} MCP servers', { count }));
const pluginCount = (count: number) => format(tn('{$count} plugin', '{$count} plugins', { count }));

/** A one-line summary of the Extension's landed pieces, split agent vs UI. */
function pieceSummary(extra: MarketplaceExtensionSummary): {
  agent: string[];
  ui: string[];
} {
  const agent: string[] = [];
  const skills = extra.skills?.length ?? 0;
  const mcpServers = extra.mcpServers?.length ?? 0;
  const plugins = extra.plugins?.length ?? 0;
  if (skills > 0) agent.push(skillCount(skills));
  if (mcpServers > 0) agent.push(mcpServerCount(mcpServers));
  if (plugins > 0) agent.push(pluginCount(plugins));
  const ui = extra.uiPlugins ?? [];
  return { agent, ui };
}

/** A version as the catalog shows it (`v1.2.0`). */
function versionLabel(version: string): string {
  return format(t({ comment: 'A version number, e.g. v1.2.0.' })`v${version}`);
}

/** The calls the framework makes. */
export type MarketplaceApi = Pick<
  typeof apiClient,
  | 'browseMarketplace'
  | 'listExtensions'
  | 'setExtensionDefaults'
  | 'reloadConfig'
  | 'planExtensionInstall'
  | 'installExtension'
  | 'getExtensionGrants'
  | 'setExtensionApprovals'
  | 'revokeExtensionGrant'
>;

export function MarketplaceFramework(props: { api?: MarketplaceApi } = {}) {
  const api: MarketplaceApi = props.api ?? apiClient;
  const [catalog, { mutate: mutateCatalog, refetch: refetchCatalog }] = createResource(() =>
    api.browseMarketplace(),
  );
  const [effective, { refetch: refetchEffective }] = createResource<ExtensionsListResponse>(() =>
    api.listExtensions(),
  );
  const [scope, setScope] = createSignal<ExtensionOptionsScope>('org');
  const [busy, setBusy] = createSignal<string | null>(null);
  const [reloading, setReloading] = createSignal(false);
  const [error, setError] = createSignal<string | null>(null);
  const [installed, setInstalled] = createSignal<string[]>([]);

  // The approval screen: an install's plan, or an installed Extension's grants.
  const [plan, setPlan] = createSignal<ExtensionInstallPlanResponse | null>(null);
  const [grants, setGrants] = createSignal<ExtensionGrantsResponse | null>(null);
  const [screenError, setScreenError] = createSignal<string | undefined>(undefined);

  const isInEffective = (name: string) =>
    (effective()?.default ?? []).includes(name) || installed().includes(name);

  const message = (err: unknown, fallback: string) =>
    err instanceof Error ? err.message : fallback;

  /** Install, first step: what each part requests, for the approval screen. */
  const handleInstall = async (extra: MarketplaceExtensionSummary) => {
    if (busy()) return;
    setBusy(extra.name);
    setError(null);
    try {
      setScreenError(undefined);
      setPlan(
        await api.planExtensionInstall({
          name: extra.name,
          marketplace: catalog()?.registry ?? '',
        }),
      );
    } catch (err) {
      const name = extra.name;
      setError(message(err, format(t`Failed to read what ${name} requests`)));
    } finally {
      setBusy(null);
    }
  };

  /** Install, second step: install with the approvals, then record enablement
   *  by adding the Extension to the scope's enabled set. */
  const confirmInstall = async (approvals: ExtensionPartApproval[]) => {
    const pending = plan();
    if (!pending || busy()) return;
    setBusy(pending.extension);
    setScreenError(undefined);
    try {
      await api.installExtension({
        name: `${pending.extension}@${pending.version}`,
        marketplace: catalog()?.registry ?? '',
        approvals,
      });
      await api.setExtensionDefaults({ scope: scope(), add: [{ name: pending.extension }] });
      setInstalled(prev =>
        prev.includes(pending.extension) ? prev : [...prev, pending.extension],
      );
      setPlan(null);
      await refetchEffective();
    } catch (err) {
      const name = pending.extension;
      setScreenError(message(err, format(t`Failed to install ${name}`)));
    } finally {
      setBusy(null);
    }
  };

  const openGrants = async (name: string) => {
    if (busy()) return;
    setBusy(name);
    setError(null);
    try {
      setScreenError(undefined);
      setGrants(await api.getExtensionGrants(name));
    } catch (err) {
      setError(message(err, format(t`Failed to read ${name}'s grants`)));
    } finally {
      setBusy(null);
    }
  };

  const changeGrants = async (change: () => Promise<ExtensionGrantsResponse>) => {
    const current = grants();
    if (!current || busy()) return;
    setBusy(current.extension);
    setScreenError(undefined);
    try {
      setGrants(await change());
    } catch (err) {
      const name = current.extension;
      setScreenError(message(err, format(t`Failed to change ${name}'s grants`)));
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
          extensions: market.catalog.map(entry => {
            const existing = prev?.extensions?.find(e => e.name === entry.name);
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
      setError(err instanceof Error ? err.message : format(t`Reload failed`));
    } finally {
      setReloading(false);
    }
  };

  return (
    <div class="mx-auto max-w-5xl space-y-6 px-4 py-6" data-testid="marketplace-framework">
      <Show when={plan()}>
        {pending => (
          <ExtensionGrants
            mode="install"
            extension={pending().extension}
            version={pending().version}
            publisher={pending().publisher}
            parts={pending().parts.map(part => ({
              ...part,
              approved: [],
              effective: [],
              missingRequired: [],
            }))}
            busy={busy() === pending().extension}
            error={screenError()}
            onInstall={approvals => void confirmInstall(approvals)}
            onCancel={() => setPlan(null)}
          />
        )}
      </Show>
      <Show when={grants()}>
        {current => (
          <div>
            <ExtensionGrants
              mode="installed"
              extension={current().extension}
              version={current().version}
              publisher={current().publisher}
              parts={current().parts}
              busy={busy() === current().extension}
              error={screenError()}
              onSetApproval={approval =>
                void changeGrants(() =>
                  api.setExtensionApprovals(current().extension, { approvals: [approval] }),
                )
              }
              onRevoke={(
                partType: ExtensionPartType,
                partId: string,
                access: CapabilityAccessDocument,
              ) =>
                void changeGrants(() =>
                  api.revokeExtensionGrant(current().extension, { partType, partId, access }),
                )
              }
            />
            <div class="flex justify-end">
              <button type="button" class="btn btn-secondary" onClick={() => setGrants(null)}>
                {format(t({ ctx: 'verb' })`Close`)}
              </button>
            </div>
          </div>
        )}
      </Show>
      <div class="flex items-center justify-between">
        <div>
          <h1 class="text-xl font-semibold text-heading">{format(t`Marketplace`)}</h1>
          <p class="mt-1 text-sm text-secondary">
            {format(
              t`Browse the offered catalog and install an Extension in-product. Installing lands the Extension's agent pieces and its workspace UI surfaces under the one install path.`,
            )}
          </p>
        </div>
        <div class="flex items-center gap-2">
          <label class="text-xs text-secondary" for="mp-scope">
            {format(
              t({
                comment: 'Followed by the scope an installed Extension is enabled at.',
              })`Enable at`,
            )}
          </label>
          <select
            id="mp-scope"
            aria-label={format(t`Install scope`)}
            value={scope()}
            onChange={event => setScope(event.currentTarget.value as ExtensionOptionsScope)}
            class="rounded-lg border border-bdr bg-surface-hover px-2 py-1.5 text-sm text-primary"
          >
            <For each={INSTALL_SCOPES}>
              {s => <option value={s}>{format(INSTALL_SCOPE_LABEL[s])}</option>}
            </For>
          </select>
          <button
            type="button"
            disabled={reloading()}
            onClick={() => void handleReload()}
            class="rounded-lg border border-bdr px-3 py-1.5 text-sm text-secondary transition-colors hover:border-brand/50 hover:text-brand disabled:opacity-50"
          >
            {reloading() ? format(t`Reloading…`) : format(t`Reload catalog`)}
          </button>
        </div>
      </div>

      <Show when={error()}>
        <div
          role="alert"
          class="rounded-lg border border-danger/40 bg-danger/10 px-3 py-2 text-sm text-danger"
          dir="auto"
        >
          {error()}
        </div>
      </Show>

      <Show
        when={!catalog.loading}
        fallback={<p class="text-sm text-secondary">{format(t`Loading catalog…`)}</p>}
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
                {(() => {
                  const reason =
                    catalog.error instanceof Error ? catalog.error.message : String(catalog.error);
                  return format(t`The catalog could not be read: ${reason}`);
                })()}
              </span>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => void refetchCatalog()}
              >
                {format(t({ ctx: 'verb' })`Retry`)}
              </button>
            </div>
          }
        >
          <Show
            when={(catalog()?.extensions?.length ?? 0) > 0}
            fallback={<p class="text-sm text-secondary">{format(t`No Extensions offered.`)}</p>}
          >
            <div class="space-y-3" data-testid="marketplace-catalog">
              <For each={catalog()?.extensions ?? []}>
                {extra => {
                  const pieces = pieceSummary(extra);
                  return (
                    <div class="rounded-xl border border-default bg-surface-overlay p-4">
                      <div class="flex items-start justify-between gap-4">
                        <div>
                          <div class="flex items-center gap-2">
                            <p class="text-sm font-medium text-heading" dir="auto">
                              {extra.title ?? extra.name}
                            </p>
                            <span
                              class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-secondary"
                              dir="ltr"
                            >
                              {versionLabel(extra.latestVersion)}
                            </span>
                            <Show when={extra.privileged}>
                              <span class="rounded-full bg-warning/20 px-2 py-0.5 text-xs text-warning">
                                {format(
                                  t({
                                    comment: 'Marks an Extension that needs privileged access.',
                                  })`privileged`,
                                )}
                              </span>
                            </Show>
                          </div>
                          <p class="mt-1 text-xs text-secondary" dir="auto">
                            {extra.description}
                          </p>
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
                                  {format(
                                    t({
                                      comment:
                                        'A workspace UI plugin the Extension installs; the placeholder is its id.',
                                    })`ui: ${p}`,
                                  )}
                                </span>
                              )}
                            </For>
                          </div>
                        </div>
                        <div class="shrink-0">
                          <Show
                            when={!isInEffective(extra.name)}
                            fallback={
                              <div class="flex items-center gap-2">
                                <span
                                  class="rounded-full bg-brand/20 px-3 py-1 text-xs text-brand"
                                  data-testid={`installed-${extra.name}`}
                                >
                                  {format(
                                    t({ comment: 'An Extension that is installed.' })`installed`,
                                  )}
                                </span>
                                <button
                                  type="button"
                                  class="btn btn-secondary btn-sm"
                                  disabled={busy() === extra.name}
                                  aria-label={(() => {
                                    const name = extra.name;
                                    return format(t`Grants of ${name}`);
                                  })()}
                                  onClick={() => void openGrants(extra.name)}
                                >
                                  {format(
                                    t({
                                      comment: "Opens an installed Extension's grants.",
                                    })`Grants`,
                                  )}
                                </button>
                              </div>
                            }
                          >
                            <button
                              type="button"
                              disabled={busy() === extra.name}
                              onClick={() => void handleInstall(extra)}
                              aria-label={(() => {
                                const name = extra.name;
                                return format(t`Install ${name}`);
                              })()}
                              class="rounded-lg border border-brand/50 bg-brand/20 px-4 py-1.5 text-sm font-medium text-brand transition-colors hover:bg-brand/30 disabled:opacity-50"
                            >
                              {busy() === extra.name
                                ? format(t`Installing…`)
                                : format(t({ ctx: 'verb' })`Install`)}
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
        <h2 class="text-sm font-semibold text-heading">
          {format(t`Effective default Extensions`)}
        </h2>
        <p class="mt-1 text-xs text-secondary">
          {format(t`The layered enabled set installs reflect into.`)}
        </p>
        <div class="mt-2 flex flex-wrap gap-1.5" data-testid="effective-set">
          <For
            each={effective()?.default ?? []}
            fallback={
              <span class="text-xs text-secondary">
                {format(t({ comment: 'No Extension is enabled by default.' })`None`)}
              </span>
            }
          >
            {name => (
              <span
                class="rounded-full bg-surface-hover px-2 py-0.5 text-xs text-primary"
                dir="ltr"
              >
                {name}
              </span>
            )}
          </For>
        </div>
      </div>
    </div>
  );
}
