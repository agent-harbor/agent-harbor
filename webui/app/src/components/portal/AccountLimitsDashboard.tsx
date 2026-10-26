/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AccountLimitsDashboard (Account-Limits-Dashboard AL5).
 *
 * Draws the account limits page from the view model's `DashboardModel`: the
 * sort toggle and filters, one group per limit provider (or one flat list in
 * availability order), and one card per account with its window meters,
 * reset countdowns, availability, provenance, collector notes and credential
 * expiry. It is presentational: the route owns the data, the SSE stream and
 * the clock, and rebuilds the model every second so the countdowns tick.
 *
 * It renders only the render model, a whitelist projection of the wire
 * objects (`account-limits-vm.ts`), so no token, cookie or seed can reach the
 * DOM.
 *
 * Manual refresh (AL11b): each card with a limit source has a Refresh button,
 * and the toolbar a "Refresh all". The route sends the requests and tracks
 * their outcome; this component draws the view model's `RefreshButtonModel`
 * and `RefreshAllModel`. A button that cannot be used now is
 * `aria-disabled`, not `disabled`: a disabled button drops keyboard focus in
 * some browsers, and a refresh disables the very button the user just
 * pressed, so it would lose focus on every press.
 *
 * Accessibility: each meter is a `role="meter"` with its value and label, the
 * status is always spelled out beside the color, and the controls are native
 * buttons and selects with labels. Each Refresh button is named after its
 * account and described by its outcome line, a polite live region
 * (`role="status"`) that stays in the DOM so a screen reader announces each
 * change of it.
 */

import { createMemo, For, Show, type JSX } from 'solid-js';

import type {
  AccountCardModel,
  AccountLimitsFilters,
  AccountLimitsSortMode,
  AccountStateFilter,
  CredentialDeviceModel,
  DashboardModel,
  LimitTone,
  RefreshAllModel,
  RefreshButtonModel,
  RefreshTone,
  WindowFreshness,
  WindowMeterModel,
} from '../../viewmodel/account-limits-vm';
import type { UrgencySeverity } from '../../viewmodel/credentials-vm';

// =============================================================================
// Props
// =============================================================================

/** How the page currently receives updates. */
export type LiveMode = 'connecting' | 'live' | 'polling';

export interface AccountLimitsDashboardProps {
  model: DashboardModel;
  sort: AccountLimitsSortMode;
  onSortChange: (sort: AccountLimitsSortMode) => void;
  filters: AccountLimitsFilters;
  onFiltersChange: (filters: AccountLimitsFilters) => void;
  live: LiveMode;
  /**
   * The account a link opened the page on (`#<account_id>`, from the
   * Credentials page): its card is marked and the route scrolls to it.
   */
  focusAccountId?: string | null;
  /** Ask for a manual refresh of one account (AL11b); no buttons without it. */
  onRefresh?: (accountId: string) => void;
  /** Ask for a manual refresh of every account; no "Refresh all" without it. */
  onRefreshAll?: () => void;
  /** The "Refresh all" button's state. */
  refreshAll?: RefreshAllModel;
}

const REFRESH_TONE_TEXT: Record<RefreshTone, string> = {
  progress: 'text-secondary',
  ok: 'text-status-success',
  info: 'text-secondary',
  warning: 'text-status-warning',
  error: 'text-status-error',
};

const REFRESH_BUTTON_CLASS =
  'shrink-0 rounded-md border border-bdr px-2.5 py-1 text-xs font-medium text-primary ' +
  'transition-colors hover:bg-surface-hover aria-disabled:cursor-not-allowed ' +
  'aria-disabled:opacity-60 aria-disabled:hover:bg-transparent';

// =============================================================================
// Design-token mappings (view layer only)
// =============================================================================

const TONE_BAR: Record<LimitTone, string> = {
  ok: 'bg-status-success',
  warning: 'bg-status-warning',
  limited: 'bg-status-error',
  unknown: 'bg-status-neutral',
};

const TONE_BADGE: Record<LimitTone, string> = {
  ok: 'border-status-success/40 bg-status-success/10 text-status-success',
  warning: 'border-status-warning/40 bg-status-warning/10 text-status-warning',
  limited: 'border-status-error/40 bg-status-error/10 text-status-error',
  unknown: 'border-bdr bg-surface-inset text-secondary',
};

/** The provenance badge's tone: a held reading is authoritative, never "stale". */
const FRESHNESS_TONE: Record<WindowFreshness, LimitTone> = {
  fresh: 'ok',
  held: 'limited',
  stale: 'warning',
  rolled_over: 'unknown',
};

const SEVERITY_TEXT: Record<UrgencySeverity, string> = {
  ok: 'text-secondary',
  info: 'text-secondary',
  warn: 'text-status-warning',
  critical: 'text-status-error',
};

const STATE_FILTERS: Array<{ value: AccountStateFilter; label: string }> = [
  { value: 'all', label: 'All states' },
  { value: 'available', label: 'Available' },
  { value: 'limited', label: 'Limited' },
  { value: 'signed_out', label: 'Signed out' },
  { value: 'stale', label: 'Stale' },
];

const LIVE_LABEL: Record<LiveMode, string> = {
  connecting: 'Connecting…',
  live: 'Live',
  polling: 'Updating every 60 s',
};

/** A DOM-safe id fragment for an account id (`claude:work-a` → `claude-work-a`). */
function testIdOf(accountId: string): string {
  return accountId.replace(/[^A-Za-z0-9_-]/g, '-');
}

/**
 * `For` keyed by a string key instead of by object identity.
 *
 * The route rebuilds the whole render model every second so the countdowns
 * tick, which gives every group, card, meter and expiry row a new object each
 * time. Solid's `For` keys by identity, so it would tear down and recreate
 * every card's DOM once a second: an expanded "N more devices" would snap
 * shut, keyboard focus inside a card would be lost, and assistive technology
 * would see the meters replaced. Keying by `keyOf` (the account id, the
 * window key, …) keeps each node and updates its text in place; a change of
 * order within a group (an SSE update in the availability order) moves the
 * existing nodes.
 */
function KeyedFor<T>(props: {
  each: readonly T[];
  keyOf: (item: T) => string;
  children: (item: () => T) => JSX.Element;
}): JSX.Element {
  const keys = createMemo(() => props.each.map(item => props.keyOf(item)));
  const byKey = createMemo(() => new Map(props.each.map(item => [props.keyOf(item), item])));
  return (
    <For each={keys()}>
      {key => {
        // A removed key's row is disposed right after `byKey` drops it; until
        // then it keeps the item it last had rather than reading `undefined`.
        let last = byKey().get(key) as T;
        return props.children(() => {
          const current = byKey().get(key);
          if (current !== undefined) last = current;
          return last;
        });
      }}
    </For>
  );
}

// =============================================================================
// Pieces
// =============================================================================

function Meter(props: { meter: WindowMeterModel; accountTestId: string }) {
  const testId = () => `limit-window-${props.accountTestId}-${testIdOf(props.meter.key)}`;
  return (
    <div
      class="space-y-1"
      data-testid={testId()}
      data-freshness={props.meter.freshness}
      data-tone={props.meter.tone}
    >
      <div class="flex items-baseline justify-between gap-2 text-xs">
        <span class="font-medium text-primary">{props.meter.label}</span>
        <Show
          when={props.meter.display === 'meter'}
          fallback={
            <span class="font-mono text-primary" data-testid={`${testId()}-balance`}>
              {props.meter.balanceLabel}
            </span>
          }
        >
          <span class="font-mono text-primary" data-testid={`${testId()}-percent`}>
            {props.meter.percentLabel}
            <Show when={props.meter.usedLabel}>
              <span class="ml-1 text-muted">({props.meter.usedLabel})</span>
            </Show>
          </span>
        </Show>
      </div>
      <Show when={props.meter.display === 'meter'}>
        <div
          role="meter"
          aria-label={`${props.meter.label} used`}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={props.meter.barPercent ?? undefined}
          aria-valuetext={props.meter.percentLabel}
          class={`h-1.5 w-full overflow-hidden rounded-full bg-bdr ${
            props.meter.freshness === 'rolled_over'
              ? 'border border-dashed border-bdr-interactive'
              : ''
          }`}
        >
          <Show when={props.meter.barPercent !== null && props.meter.freshness !== 'rolled_over'}>
            <div
              class={`h-full rounded-full ${TONE_BAR[props.meter.tone]}`}
              style={{ width: `${props.meter.barPercent ?? 0}%` }}
            />
          </Show>
        </div>
      </Show>
      <Show when={props.meter.resetLabel}>
        <p
          class={`text-[11px] ${props.meter.freshness === 'held' ? 'text-status-error' : 'text-muted'}`}
          title={props.meter.resetClock ? `Reset at ${props.meter.resetClock}` : undefined}
          data-testid={`${testId()}-reset`}
        >
          {props.meter.resetLabel}
        </p>
      </Show>
    </div>
  );
}

function CredentialFacts(props: { device: CredentialDeviceModel; accountTestId: string }) {
  return (
    <div
      class="space-y-1.5 text-xs"
      data-testid={`credential-${props.accountTestId}-${testIdOf(props.device.deviceId)}`}
    >
      <div class="flex flex-wrap items-center gap-x-3 gap-y-1 text-secondary">
        <span class="font-medium text-primary">{props.device.signedInLabel}</span>
        <Show when={props.device.kindLabel}>
          <span>{props.device.kindLabel}</span>
        </Show>
        <Show when={props.device.planTier}>
          <span>Plan: {props.device.planTier}</span>
        </Show>
        <Show when={props.device.lastVerifiedLabel}>
          <span>Verified {props.device.lastVerifiedLabel}</span>
        </Show>
      </div>
      <Show when={props.device.expiries.length > 0}>
        <dl class="grid grid-cols-[auto_1fr] gap-x-3 gap-y-0.5">
          <KeyedFor each={props.device.expiries} keyOf={row => row.kind}>
            {row => (
              <>
                <dt class="text-muted">{row().label}</dt>
                <dd
                  class={SEVERITY_TEXT[row().severity]}
                  data-testid={`expiry-${props.accountTestId}-${row().kind}`}
                  data-severity={row().severity}
                >
                  {row().value}
                </dd>
              </>
            )}
          </KeyedFor>
        </dl>
      </Show>
      <Show when={props.device.factors.length > 0}>
        <ul class="flex flex-wrap gap-1.5" aria-label="Enrolled sign-in factors">
          <KeyedFor
            each={props.device.factors}
            keyOf={factor => `${factor.kindLabel}\u0000${factor.label}`}
          >
            {factor => (
              <li class="rounded border border-bdr bg-surface-inset px-1.5 py-0.5 text-[11px] text-secondary">
                {factor().kindLabel}: {factor().label}
              </li>
            )}
          </KeyedFor>
        </ul>
      </Show>
    </div>
  );
}

/**
 * A card's Refresh button and its outcome line. The line is always rendered
 * (empty when there is nothing to say), so that the live region exists
 * before its first announcement.
 */
function RefreshControl(props: {
  refresh: RefreshButtonModel;
  accountTestId: string;
  onRefresh: () => void;
}) {
  const statusId = () => `account-limits-refresh-status-${props.accountTestId}`;
  return (
    <div class="flex items-start gap-3">
      <button
        type="button"
        class={REFRESH_BUTTON_CLASS}
        data-testid={`account-limits-refresh-${props.accountTestId}`}
        aria-label={props.refresh.ariaLabel}
        aria-describedby={statusId()}
        aria-disabled={props.refresh.disabled ? 'true' : undefined}
        aria-busy={props.refresh.busy ? 'true' : undefined}
        onClick={() => {
          if (!props.refresh.disabled) props.onRefresh();
        }}
      >
        {props.refresh.label}
      </button>
      <p
        id={statusId()}
        role="status"
        class={`min-w-0 pt-1 text-[11px] ${
          props.refresh.tone ? REFRESH_TONE_TEXT[props.refresh.tone] : 'text-muted'
        }`}
        data-testid={`account-limits-refresh-status-${props.accountTestId}`}
        data-tone={props.refresh.tone ?? undefined}
      >
        {props.refresh.status ?? ''}
      </p>
    </div>
  );
}

function AccountCard(props: {
  card: AccountCardModel;
  focused: boolean;
  onRefresh?: ((accountId: string) => void) | undefined;
}) {
  const testId = () => testIdOf(props.card.accountId);
  return (
    <article
      // The fragment target of `/portal/account-limits#<account_id>`.
      id={props.card.accountId}
      tabIndex={-1}
      class={`flex flex-col gap-3 rounded-lg border bg-surface-card p-4 ${
        props.focused ? 'border-brand-primary ring-2 ring-brand-primary' : 'border-bdr'
      }`}
      data-focused={props.focused ? 'true' : undefined}
      data-testid={`account-limits-card-${testId()}`}
      data-account-id={props.card.accountId}
      aria-labelledby={`account-limits-title-${testId()}`}
    >
      <header class="flex items-start justify-between gap-3">
        <div class="min-w-0">
          <h3
            id={`account-limits-title-${testId()}`}
            class="truncate text-sm font-semibold text-heading"
          >
            {props.card.name}
          </h3>
          <p class="text-xs text-muted">
            {props.card.agent} · {props.card.providerLabel}
            <Show when={props.card.planTier}> · {props.card.planTier}</Show>
          </p>
        </div>
        <span
          class={`shrink-0 rounded-full border px-2 py-0.5 text-[11px] font-medium ${TONE_BADGE[props.card.availability.tone]}`}
          data-testid={`account-limits-availability-${testId()}`}
          data-state={props.card.availability.state}
        >
          {props.card.availability.label}
        </span>
      </header>

      <Show when={props.card.noLimitSource}>
        <p
          class="rounded-md border border-dashed border-bdr px-3 py-2 text-xs text-secondary"
          data-testid={`account-limits-no-source-${testId()}`}
        >
          No limit source: this provider exposes no usage limits to read.
        </p>
      </Show>
      <Show when={props.card.noObservations}>
        <p
          class="rounded-md border border-dashed border-bdr px-3 py-2 text-xs text-secondary"
          data-testid={`account-limits-no-windows-${testId()}`}
        >
          No limit observed yet. Limits appear after the account's next request through Agent
          Harbor.
        </p>
      </Show>

      <Show when={props.card.meters.length > 0}>
        <div class="space-y-3">
          <KeyedFor each={props.card.meters} keyOf={meter => meter.key}>
            {meter => <Meter meter={meter()} accountTestId={testId()} />}
          </KeyedFor>
        </div>
      </Show>

      {/* AL27: the account's bankable resets (Codex count, Claude availability); shown only
          for an account whose provider reported the feature, 0 included. */}
      <Show when={props.card.bankableResets}>
        {banked => (
          <p
            class="flex items-baseline justify-between gap-2 text-xs"
            data-testid={`account-limits-banked-resets-${testId()}`}
            data-count={banked().count}
            data-stale={banked().stale ? 'true' : undefined}
            data-confirmed={banked().confirmed ? 'true' : 'false'}
          >
            <span class="font-medium text-primary">Resets</span>
            <span class="font-mono text-primary">
              {banked().label}
              <span class="ml-1 text-muted">
                (as of {banked().age}
                {banked().stale ? ', stale' : ''}
                {banked().confirmed ? '' : ', unconfirmed'})
              </span>
            </span>
          </p>
        )}
      </Show>

      <Show when={props.card.provenance}>
        {provenance => (
          <p
            class="flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px] text-muted"
            data-testid={`account-limits-provenance-${testId()}`}
          >
            <span>
              From {provenance().source}, {provenance().age}
            </span>
            <span
              class={`rounded border px-1.5 py-px font-medium ${
                TONE_BADGE[FRESHNESS_TONE[provenance().freshness]]
              }`}
              data-testid={`account-limits-freshness-${testId()}`}
              data-freshness={provenance().freshness}
            >
              {provenance().freshnessLabel}
            </span>
            <span class="font-mono">{provenance().deviceId}</span>
          </p>
        )}
      </Show>

      <Show when={props.onRefresh !== undefined && props.card.refresh}>
        {refresh => (
          <RefreshControl
            refresh={refresh()}
            accountTestId={testId()}
            onRefresh={() => props.onRefresh?.(props.card.accountId)}
          />
        )}
      </Show>

      {/* AL25: a refresh in flight, and how a setup token is kept current. */}
      <Show when={props.card.refreshing}>
        {refreshing => (
          <p
            class="text-[11px] text-muted"
            aria-live="polite"
            data-testid={`account-limits-refreshing-${testId()}`}
          >
            {refreshing()}
          </p>
        )}
      </Show>
      <Show when={props.card.refreshNote}>
        {note => (
          <p class="text-[11px] text-muted" data-testid={`account-limits-refresh-note-${testId()}`}>
            {note()}
          </p>
        )}
      </Show>
      {/* AL26: which path served the last refresh, and the last fallback. */}
      <Show when={props.card.lastRefresh}>
        {record => (
          <p
            class={`text-[11px] ${record().tone === 'ok' ? 'text-muted' : 'text-status-warning'}`}
            data-testid={`account-limits-last-refresh-${testId()}`}
            data-source={record().source ?? undefined}
            data-fell-back={record().fellBack ? 'true' : undefined}
          >
            {record().text}
          </p>
        )}
      </Show>
      <Show when={props.card.lastFallback}>
        {record => (
          <p
            class="text-[11px] text-muted"
            data-testid={`account-limits-last-fallback-${testId()}`}
            data-source={record().source ?? undefined}
          >
            {record().text}
          </p>
        )}
      </Show>

      <For each={props.card.collectorNotes}>
        {note => (
          <p
            class="text-[11px] text-status-warning"
            data-testid={`account-limits-note-${testId()}`}
          >
            {note}
          </p>
        )}
      </For>

      <section class="border-t border-bdr pt-3" aria-label="Credential">
        {/* The CLI's CREDENTIAL kind and SOFT/HARD badge, in words (AL4b). */}
        <Show when={props.card.credentialSummary}>
          {summary => (
            <p
              class="mb-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-xs text-secondary"
              data-testid={`account-limits-credential-summary-${testId()}`}
            >
              <Show when={summary().agentLabel}>
                <span
                  class="font-medium text-primary"
                  data-testid={`account-limits-agent-credential-${testId()}`}
                >
                  {summary().agentLabel}
                </span>
              </Show>
              <span data-testid={`account-limits-soft-hard-${testId()}`}>
                Soft: {summary().softLabel} · Hard: {summary().hardLabel}
              </span>
            </p>
          )}
        </Show>
        <Show
          when={props.card.credential}
          fallback={
            <p class="text-xs text-muted" data-testid={`account-limits-no-credential-${testId()}`}>
              Credential expiry not recorded yet.
            </p>
          }
        >
          {device => <CredentialFacts device={device()} accountTestId={testId()} />}
        </Show>
        <Show when={props.card.otherDevices.length > 0}>
          <details class="mt-2 text-xs">
            <summary class="cursor-pointer text-secondary hover:text-heading">
              {props.card.otherDevices.length} more{' '}
              {props.card.otherDevices.length === 1 ? 'device' : 'devices'}
            </summary>
            <div class="mt-2 space-y-3">
              <KeyedFor each={props.card.otherDevices} keyOf={device => device.deviceId}>
                {device => (
                  <div>
                    <p class="mb-1 font-mono text-[11px] text-muted">{device().deviceId}</p>
                    <CredentialFacts device={device()} accountTestId={testId()} />
                  </div>
                )}
              </KeyedFor>
            </div>
          </details>
        </Show>
      </section>
    </article>
  );
}

// =============================================================================
// Component
// =============================================================================

export const AccountLimitsDashboard = (props: AccountLimitsDashboardProps) => {
  const sortButton = (value: AccountLimitsSortMode, label: string) => (
    <button
      type="button"
      aria-pressed={props.sort === value}
      data-testid={`account-limits-sort-${value}`}
      class={`rounded-md px-3 py-1.5 text-xs font-medium transition-colors ${
        props.sort === value
          ? 'bg-brand-primary text-[var(--text-inverse)]'
          : 'text-secondary hover:bg-surface-hover hover:text-heading'
      }`}
      onClick={() => props.onSortChange(value)}
    >
      {label}
    </button>
  );

  return (
    <div class="space-y-5" data-testid="account-limits-dashboard">
      <div class="flex flex-wrap items-center gap-3">
        <div
          class="flex items-center gap-1 rounded-lg border border-bdr bg-surface-card p-1"
          role="group"
          aria-label="Order"
        >
          {sortButton('provider', 'By provider')}
          {sortButton('availability', 'Soonest available')}
        </div>
        <label class="flex items-center gap-2 text-xs text-secondary">
          <span>Provider</span>
          <select
            class="rounded-md border border-bdr bg-surface-card px-2 py-1.5 text-xs text-primary"
            data-testid="account-limits-filter-provider"
            value={props.filters.provider}
            onChange={event =>
              props.onFiltersChange({ ...props.filters, provider: event.currentTarget.value })
            }
          >
            <option value="all">All providers</option>
            <KeyedFor each={props.model.providers} keyOf={option => option.provider}>
              {option => <option value={option().provider}>{option().label}</option>}
            </KeyedFor>
          </select>
        </label>
        <label class="flex items-center gap-2 text-xs text-secondary">
          <span>State</span>
          <select
            class="rounded-md border border-bdr bg-surface-card px-2 py-1.5 text-xs text-primary"
            data-testid="account-limits-filter-state"
            value={props.filters.state}
            onChange={event =>
              props.onFiltersChange({
                ...props.filters,
                state: event.currentTarget.value as AccountStateFilter,
              })
            }
          >
            <For each={STATE_FILTERS}>
              {option => <option value={option.value}>{option.label}</option>}
            </For>
          </select>
        </label>
        <Show when={props.onRefreshAll !== undefined && props.refreshAll}>
          {refreshAll => (
            <div class="flex items-center gap-2">
              <button
                type="button"
                class={REFRESH_BUTTON_CLASS}
                data-testid="account-limits-refresh-all"
                aria-describedby="account-limits-refresh-all-status"
                aria-disabled={refreshAll().disabled ? 'true' : undefined}
                aria-busy={refreshAll().busy ? 'true' : undefined}
                onClick={() => {
                  if (!refreshAll().disabled) props.onRefreshAll?.();
                }}
              >
                {refreshAll().label}
              </button>
              <span
                id="account-limits-refresh-all-status"
                role="status"
                class="text-xs text-secondary"
                data-testid="account-limits-refresh-all-status"
              >
                {refreshAll().status ?? ''}
              </span>
            </div>
          )}
        </Show>
        <span
          class="ml-auto flex items-center gap-1.5 text-xs text-muted"
          data-testid="account-limits-live"
          data-live={props.live}
          role="status"
        >
          <span
            aria-hidden="true"
            class={`h-1.5 w-1.5 rounded-full ${
              props.live === 'live' ? 'bg-status-success' : 'bg-status-neutral'
            }`}
          />
          {LIVE_LABEL[props.live]}
          <Show when={props.model.shownAccounts !== props.model.totalAccounts}>
            <span>
              · {props.model.shownAccounts} of {props.model.totalAccounts} accounts
            </span>
          </Show>
        </span>
      </div>

      {/* AL16: where the merged state comes from. */}
      <Show when={props.model.syncLine}>
        {line => (
          <p
            class={`text-xs ${
              line().tone === 'warning'
                ? 'text-status-warning'
                : line().tone === 'ok'
                  ? 'text-secondary'
                  : 'text-muted'
            }`}
            role="status"
            data-testid="account-limits-sync-status"
            data-tone={line().tone}
          >
            {line().text}
          </p>
        )}
      </Show>

      <Show
        when={props.model.totalAccounts > 0}
        fallback={
          <div
            class="rounded-lg border border-bdr bg-surface-card px-4 py-12 text-center"
            data-testid="account-limits-empty"
          >
            <p class="text-sm text-secondary">No accounts yet</p>
            <p class="mt-1 text-xs text-muted">
              Add an agent account on the Credentials page to see its limits here.
            </p>
          </div>
        }
      >
        <Show
          when={props.model.shownAccounts > 0}
          fallback={
            <p class="text-sm text-muted" data-testid="account-limits-filtered-empty">
              No account matches these filters.
            </p>
          }
        >
          <KeyedFor each={props.model.groups} keyOf={group => group.provider}>
            {group => (
              <section
                class="space-y-3"
                data-testid={`account-limits-group-${testIdOf(group().provider)}`}
                aria-label={group().label}
              >
                <Show when={props.sort === 'provider'}>
                  <h2 class="text-sm font-semibold text-heading">{group().label}</h2>
                </Show>
                <div class="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
                  <KeyedFor each={group().cards} keyOf={card => card.accountId}>
                    {card => (
                      <AccountCard
                        card={card()}
                        focused={props.focusAccountId === card().accountId}
                        onRefresh={props.onRefresh}
                      />
                    )}
                  </KeyedFor>
                </div>
              </section>
            )}
          </KeyedFor>
        </Show>
      </Show>
    </div>
  );
};
