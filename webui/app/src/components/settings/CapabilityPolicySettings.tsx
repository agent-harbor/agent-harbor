/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Capability policy (specs/Interactive-Login-Requests.md APR-AREQ7
 * to APR-AREQ11): the preset picker, the table of every capability's effect
 * per context with its source and the workspace defaults, editing an entry
 * (its effect, limits and cancel window), the review of every effect a change
 * would change before it is saved, the APR-AREQ6 confirmation a `spend` or
 * `binding` capability made unattended needs, the pending requests a
 * loosening would settle, and the audit trail.
 *
 * A thin renderer over {@link CapabilityPolicyVM}; every effect shown is the
 * server's. Changing the policy happens only here: the CLI reads it.
 */

import { For, Show, createSignal, onMount, type JSX } from 'solid-js';
import type { PolicyEffect, PolicyEntry, PolicyPreset } from '@agent-harbor/rest-client';
import { format, t, tn, verbatim } from '@agent-harbor/webui-shared/l10n';
import {
  CapabilityPolicyVM,
  describeChange,
  describeSource,
  type CapabilityPolicyApi,
} from '@agent-harbor/webui-shared/viewmodel/capability-policy-vm';
import { useSettingsServices } from '~/pages/settings/services-context';
import type { SettingsApi } from '~/pages/settings/services';

const EFFECTS: PolicyEffect[] = ['unattended', 'approval', 'denied'];

/** The REST calls of the page, over the Settings page's API. */
export function capabilityPolicyApi(apiClient: SettingsApi): CapabilityPolicyApi {
  return {
    getPolicy: workspace => apiClient.getCapabilityPolicy(workspace),
    listCapabilities: workspace => apiClient.listCapabilities(workspace),
    listPresets: () => apiClient.listPolicyPresets(),
    preview: (patch, revision, workspace) =>
      apiClient.previewCapabilityPolicy('workspace', patch as Record<string, unknown>, {
        revision,
        ...(workspace ? { workspace } : {}),
      }),
    patch: (patch, revision, workspace) =>
      apiClient.patchCapabilityPolicy('workspace', patch as Record<string, unknown>, {
        revision,
        ...(workspace ? { workspace } : {}),
      }),
    listPendingSettlements: workspace => apiClient.listPendingSettlements(workspace),
    settlePending: (requestIds, workspace) =>
      apiClient.settlePendingRequests(requestIds, workspace),
  };
}

export interface CapabilityPolicySettingsProps {
  /** The view model; a page builds one over {@link capabilityPolicyApi}. */
  vm?: CapabilityPolicyVM;
  /** The workspace (`ws_<ULID>`); absent: the tenant default. */
  workspace?: string;
}

export function CapabilityPolicySettings(props: CapabilityPolicySettingsProps): JSX.Element {
  const services = useSettingsServices();
  const vm = props.vm ?? new CapabilityPolicyVM(capabilityPolicyApi(services.api), props.workspace);
  const [tick, setTick] = createSignal(0);
  const read = <T,>(get: () => T): T => {
    void tick();
    return get();
  };
  const bump = (): void => {
    setTick(n => n + 1);
  };
  async function run(action: () => Promise<unknown>): Promise<void> {
    const pending = action();
    bump();
    await pending;
    bump();
  }

  // The entry editor.
  const [key, setKey] = createSignal('');
  const [effect, setEffect] = createSignal<PolicyEffect>('approval');
  const [window, setWindow] = createSignal('');
  const [perStep, setPerStep] = createSignal('');
  const [period, setPeriod] = createSignal('');
  const [currency, setCurrency] = createSignal('');

  function editEntry(entryKey: string, entry: PolicyEntry | undefined): void {
    setKey(entryKey);
    setEffect(entry?.effect ?? entry?.session ?? 'approval');
    setWindow(entry?.cancelWindowSeconds === undefined ? '' : String(entry.cancelWindowSeconds));
    setPerStep(
      entry?.limits?.maxPerStepMinor === undefined ? '' : String(entry.limits.maxPerStepMinor),
    );
    setPeriod(
      entry?.limits?.periodCap === undefined ? '' : String(entry.limits.periodCap.maxMinor),
    );
    setCurrency(entry?.limits?.currency ?? '');
  }

  function applyEntry(): void {
    const name = key().trim();
    if (!name) return;
    const entry: PolicyEntry = { effect: effect() };
    if (window().trim()) entry.cancelWindowSeconds = Number(window());
    if (perStep().trim() || period().trim()) {
      entry.limits = {
        ...(perStep().trim() ? { maxPerStepMinor: Number(perStep()) } : {}),
        ...(period().trim()
          ? { periodCap: { maxMinor: Number(period()), windowSeconds: 86_400 } }
          : {}),
        ...(currency().trim() ? { currency: currency().trim().toUpperCase() } : {}),
      };
    }
    vm.setEntry(name, entry);
    bump();
  }

  onMount(() => void run(() => vm.load()));

  return (
    <section class="space-y-6" data-testid="capability-policy">
      <div>
        <h2 class="text-base font-semibold text-heading">{format(t`Capability policy`)}</h2>
        <p class="mt-1 text-sm text-secondary">
          {format(
            t`What every step and connector operation of this workspace's agents may do: run unattended, wait for a person, or be denied. The CLI shows this policy; it is changed only here.`,
          )}
        </p>
      </div>

      <Show when={read(() => vm.error)}>
        {message => (
          <p class="text-sm text-status-error" role="alert" data-testid="capability-policy-error">
            {message()}
          </p>
        )}
      </Show>
      <Show when={read(() => vm.notice)}>
        {message => (
          <p class="text-sm text-status-success-text" data-testid="capability-policy-notice">
            {message()}
          </p>
        )}
      </Show>

      <div class="flex flex-wrap items-center gap-3">
        <label class="text-sm text-secondary" for="capability-policy-preset">
          {format(t`Preset`)}
        </label>
        <select
          id="capability-policy-preset"
          class="rounded border border-bdr bg-surface px-2 py-1 text-sm"
          data-testid="capability-policy-preset"
          value={read(() => vm.preset)}
          onChange={event => {
            vm.setPreset(event.currentTarget.value as PolicyPreset);
            bump();
          }}
        >
          <For each={read(() => vm.presets)}>
            {preset => (
              <option value={preset.name} title={preset.description}>
                {preset.name}
              </option>
            )}
          </For>
        </select>
        <span class="text-xs text-muted" data-testid="capability-policy-revision">
          {(() => {
            const revision = read(() => vm.policy?.revision ?? 0);
            return read(() => vm.policy?.inherited)
              ? format(
                  t({
                    comment: 'revision is the policy revision number',
                  })`Revision ${revision} (the tenant default)`,
                )
              : format(
                  t({ comment: 'revision is the policy revision number' })`Revision ${revision}`,
                );
          })()}
        </span>
      </div>

      <table class="w-full text-start text-sm" data-testid="capability-policy-table">
        <thead>
          <tr class="text-xs uppercase text-secondary">
            <th class="py-1">{format(t`Family`)}</th>
            <th class="py-1">{format(t`Capability`)}</th>
            <th class="py-1">
              {format(t({ comment: 'The capability class column, e.g. spend or binding' })`Class`)}
            </th>
            <th class="py-1">
              {format(t({ comment: 'The column of effects inside an agent session' })`Session`)}
            </th>
            <th class="py-1">
              {format(
                t({ comment: 'The column of effects when a trigger runs the capability' })`Trigger`,
              )}
            </th>
            <th class="py-1">{format(t`Workspace default`)}</th>
            <th class="py-1" />
          </tr>
        </thead>
        <tbody>
          <For each={read(() => vm.rows)}>
            {row => (
              <tr
                class="border-t border-bdr"
                data-testid="capability-policy-row"
                data-capability={row.capability}
              >
                <td class="py-1 text-secondary">{row.family}</td>
                <td class="py-1" dir="ltr">
                  {row.capability}
                  <Show when={row.tier}>{tier => <span class="text-muted"> [{tier()}]</span>}</Show>
                </td>
                <td class="py-1 text-secondary">{row.className}</td>
                <td class="py-1" data-testid="capability-policy-session">
                  {row.session.effect}
                  <span class="text-xs text-muted"> ({describeSource(row.session.source)})</span>
                </td>
                <td class="py-1" data-testid="capability-policy-trigger">
                  <Show when={row.trigger} fallback={<span class="text-muted">—</span>}>
                    {trigger => (
                      <>
                        {trigger().effect}
                        <span class="text-xs text-muted">
                          {' '}
                          ({describeSource(trigger().source)})
                        </span>
                      </>
                    )}
                  </Show>
                </td>
                <td class="py-1 text-secondary" data-testid="capability-policy-default">
                  {row.defaultGrant ? format(t`granted to every session`) : '—'}
                </td>
                <td class="py-1">
                  <button
                    type="button"
                    class="cursor-pointer text-xs text-brand"
                    data-testid="capability-policy-edit"
                    onClick={() => editEntry(row.capability, vm.effects[row.capability])}
                  >
                    {format(t({ ctx: 'verb' })`Edit`)}
                  </button>
                </td>
              </tr>
            )}
          </For>
        </tbody>
      </table>

      <fieldset
        class="space-y-2 rounded border border-bdr p-3"
        data-testid="capability-policy-entry"
      >
        <legend class="px-1 text-sm font-medium">
          {format(t({ comment: 'A capability policy entry' })`Entry`)}
        </legend>
        <div class="flex flex-wrap gap-2">
          <input
            class="rounded border border-bdr px-2 py-1 text-sm"
            dir="ltr"
            placeholder={format(
              t({
                comment:
                  'Example entry keys; pay, class:spend, family:cms, tier:read_only and * are policy syntax and stay as they are',
              })`pay, class:spend, family:cms, tier:read_only or *`,
            )}
            aria-label={format(t`Entry key`)}
            data-testid="capability-policy-entry-key"
            value={key()}
            onInput={event => setKey(event.currentTarget.value)}
          />
          <select
            class="rounded border border-bdr px-2 py-1 text-sm"
            aria-label={format(t`Effect`)}
            data-testid="capability-policy-entry-effect"
            value={effect()}
            onChange={event => setEffect(event.currentTarget.value as PolicyEffect)}
          >
            <For each={EFFECTS}>{value => <option value={value}>{value}</option>}</For>
          </select>
          <input
            class="w-28 rounded border border-bdr px-2 py-1 text-sm"
            placeholder={format(t`cancel window (s)`)}
            aria-label={format(t`Cancel window in seconds`)}
            data-testid="capability-policy-entry-window"
            value={window()}
            onInput={event => setWindow(event.currentTarget.value)}
          />
          <input
            class="w-28 rounded border border-bdr px-2 py-1 text-sm"
            placeholder={format(
              t({ comment: "minor: the currency's minor unit, e.g. cents" })`per step (minor)`,
            )}
            aria-label={format(t`Per-step cap in minor units`)}
            data-testid="capability-policy-entry-per-step"
            value={perStep()}
            onInput={event => setPerStep(event.currentTarget.value)}
          />
          <input
            class="w-28 rounded border border-bdr px-2 py-1 text-sm"
            placeholder={format(
              t({ comment: "minor: the currency's minor unit, e.g. cents" })`per day (minor)`,
            )}
            aria-label={format(t`Cap per day in minor units`)}
            data-testid="capability-policy-entry-period"
            value={period()}
            onInput={event => setPeriod(event.currentTarget.value)}
          />
          <input
            class="w-20 rounded border border-bdr px-2 py-1 text-sm"
            placeholder={format(verbatim('EUR'))}
            aria-label={format(t`Currency`)}
            data-testid="capability-policy-entry-currency"
            value={currency()}
            onInput={event => setCurrency(event.currentTarget.value)}
          />
          <button
            type="button"
            class="cursor-pointer rounded border border-bdr px-3 py-1 text-sm"
            data-testid="capability-policy-entry-apply"
            onClick={applyEntry}
          >
            {format(t`Set entry`)}
          </button>
          <button
            type="button"
            class="cursor-pointer rounded border border-bdr px-3 py-1 text-sm"
            data-testid="capability-policy-entry-remove"
            onClick={() => {
              vm.removeEntry(key().trim());
              bump();
            }}
          >
            {format(t`Remove entry`)}
          </button>
        </div>
      </fieldset>

      <div class="flex gap-2">
        <button
          type="button"
          disabled={!read(() => vm.dirty)}
          class="cursor-pointer rounded-lg border border-bdr px-3 py-1.5 text-sm disabled:cursor-not-allowed disabled:opacity-50"
          data-testid="capability-policy-review"
          onClick={() => void run(() => vm.review())}
        >
          {format(t`Review changes`)}
        </button>
      </div>

      <Show when={read(() => vm.stage === 'reviewing' && vm.preview)}>
        {preview => (
          <div
            class="space-y-2 rounded border border-bdr p-3"
            data-testid="capability-policy-review-panel"
          >
            <h3 class="text-sm font-semibold">{format(t`These effects change when you save`)}</h3>
            <Show
              when={preview().change.effective.length > 0}
              fallback={
                <p class="text-sm text-secondary">{format(t`No capability's effect changes.`)}</p>
              }
            >
              <ul class="list-disc ps-5 text-sm" dir="ltr" data-testid="capability-policy-changes">
                <For each={preview().change.effective}>
                  {change => (
                    <li data-testid="capability-policy-change">{describeChange(change)}</li>
                  )}
                </For>
              </ul>
            </Show>
            <Show when={preview().uncapped.length > 0}>
              <p class="text-sm text-status-warning" data-testid="capability-policy-uncapped">
                {(() => {
                  const capabilities = preview().uncapped.join(', ');
                  return format(
                    t({
                      comment: 'capabilities is a comma-separated list of capability identifiers',
                    })`Unattended with no limits: ${capabilities}.`,
                  );
                })()}
              </p>
            </Show>
            <Show when={preview().confirmation}>
              {how => (
                <p class="text-sm text-status-warning" data-testid="capability-policy-confirmation">
                  {how() === 'passkey'
                    ? format(
                        t`This makes a capability that spends money or binds the organization run unattended. Saving asks you to confirm with your passkey.`,
                      )
                    : format(
                        t`This makes a capability that spends money or binds the organization run unattended. Saving asks you to confirm it is you (Touch ID, Windows Hello or your password).`,
                      )}
                </p>
              )}
            </Show>
            <button
              type="button"
              disabled={read(() => vm.stage === 'saving')}
              class="cursor-pointer rounded-lg border border-status-success/40 bg-status-success/20 px-3 py-1.5 text-sm"
              data-testid="capability-policy-save"
              onClick={() => void run(() => vm.save())}
            >
              {format(t({ ctx: 'verb' })`Save`)}
            </button>
          </div>
        )}
      </Show>

      <Show when={read(() => vm.pendingSettlements?.items.length)}>
        {count => (
          <div
            class="space-y-2 rounded border border-bdr p-3"
            data-testid="capability-policy-pending"
          >
            <p class="text-sm">
              {(() => {
                const pending = count();
                return format(
                  tn(
                    '{$pending} pending request would be settled by the new policy. Approving the ones you select records each as your own approval, confirmed one by one.',
                    '{$pending} pending requests would be settled by the new policy. Approving the ones you select records each as your own approval, confirmed one by one.',
                    { pending },
                  ),
                );
              })()}
            </p>
            <ul class="space-y-1 text-xs text-secondary">
              <For each={read(() => vm.pendingSettlements?.items ?? [])}>
                {item => (
                  <li>
                    <label class="flex items-center gap-2">
                      <input
                        type="checkbox"
                        disabled={!item.approvable}
                        checked={read(() => vm.isSelected(item.requestId))}
                        data-testid="capability-policy-pending-select"
                        data-request-id={item.requestId}
                        onChange={() => {
                          vm.toggleSelected(item.requestId);
                          bump();
                        }}
                      />
                      <span dir="auto">{item.summary}</span>
                      <Show when={!item.approvable}>
                        {(() => {
                          const reason = item.whyNot;
                          return format(
                            t({
                              comment:
                                "Follows a pending request's summary; reason is the server's explanation",
                            })`— stays pending: ${reason}`,
                          );
                        })()}
                      </Show>
                    </label>
                  </li>
                )}
              </For>
            </ul>
            <button
              type="button"
              disabled={read(() => vm.selectedCount === 0)}
              class="cursor-pointer rounded-lg border border-bdr px-3 py-1.5 text-sm disabled:cursor-not-allowed disabled:opacity-50"
              data-testid="capability-policy-settle-pending"
              onClick={() => void run(() => vm.settlePending())}
            >
              {(() => {
                const selected = read(() => vm.selectedCount);
                return format(
                  tn(
                    'Settle the {$selected} selected request',
                    'Settle the {$selected} selected requests',
                    { selected },
                  ),
                );
              })()}
            </button>
          </div>
        )}
      </Show>

      <div>
        <h3 class="text-sm font-semibold">{format(t`Audit trail`)}</h3>
        <ul class="mt-1 space-y-1 text-xs text-secondary" data-testid="capability-policy-audit">
          <For each={read(() => vm.auditTrail)}>
            {entry => (
              <li data-testid="capability-policy-audit-entry">
                {(() => {
                  const at = entry.at;
                  const actor = entry.actor ?? '';
                  const before = entry.change.revisionBefore;
                  const after = entry.change.revisionAfter;
                  return format(
                    t({
                      comment:
                        'An audit line: at is a timestamp, actor who changed the policy, before and after the revision numbers',
                    })`${at} ${actor}: revision ${before} → ${after}`,
                  );
                })()}
                <Show when={entry.change.effective.length > 0}>
                  {' '}
                  ({entry.change.effective.map(describeChange).join('; ')})
                </Show>
              </li>
            )}
          </For>
        </ul>
      </div>
    </section>
  );
}
