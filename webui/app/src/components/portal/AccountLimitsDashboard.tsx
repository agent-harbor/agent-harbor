/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * AccountLimitsDashboard (Account-Limits-Dashboard AL5; the dense table of
 * AL28, AL-WEBUI-SORT with AL-WEBUI-DENSE; the AL44 polish).
 *
 * Draws the account limits page from the view model's `DashboardModel`: the
 * sort control and filters, then a dense table with one compact row per
 * account (one table per limit provider in the "By provider" order). A row
 * shows what matters at a glance: the account with its provider icon, agent
 * and plan, the 5-hour and weekly limit bars with their ideal-burn marker and
 * their ETA to the limit (AL44; no printed percentage), the compact time to
 * each reset, the Resets count (the bankable resets, renamed by AL44), and how
 * fresh the reading is, with the row's word on a manual refresh. Everything
 * else (every window's meter with its absolute reset and status, the pacing,
 * the refresh record and fallback, the collector notes, the banked-reset
 * details, the per-account Refresh button and the credential expiry) is in the
 * row's detail, an accordion of which one row is open at a time.
 *
 * It is presentational: the route owns the data, the SSE stream, the clock
 * and the saved sort, and rebuilds the model every second so the countdowns
 * and the markers move. It renders only the render model, a whitelist
 * projection of the wire objects (`account-limits-vm.ts`), so no token,
 * cookie or seed can reach the DOM.
 *
 * **The ideal-burn marker** (spec § WebUI dashboard, "Dense table"): each bar
 * carries a vertical line at the share of its window that has elapsed
 * (`expected_pct = elapsed / length × 100`). A fill at or left of it is under
 * ideal burn (green), right of it over (amber), and a depleted window is drawn
 * full (red). The colors are the design system's status tokens; the words are
 * always in the meter's accessible value and hover text as well.
 *
 * **Responsive collapse** (least important first): the liveness column's
 * source text goes first (below `lg`), then the liveness column itself, whose
 * dot moves into the account cell (below `md`), then the agent and plan line
 * (below `sm`). The bars, the reset times and the Resets count are
 * never hidden; on the narrowest screens the table scrolls sideways inside
 * its frame rather than squeezing them.
 *
 * Where the data comes from (AL41): above the table, one `role="status"`
 * region says it, "Fleet view from hub hub-a · live" as a quiet line, or, for
 * a local copy (the hub could not be read, or the copy was asked for), a
 * warning banner naming the hub and the copy's time. A `view` event changes
 * the same element, so a switch is announced. The AL16 sync line stays below
 * it only while this device's own readings are not reaching the hub.
 *
 * **One adaptive layout** (operator principle of 2026-11-02; spec § WebUI
 * dashboard, "One adaptive layout"): this dense table is the page's only
 * layout. Where the data comes from (hub, local fallback, local only), how
 * fresh it is, and what an older server leaves out change the banners,
 * lines, cells and placeholders, never the structure: the toolbar, the view
 * line region and the table's column headers are drawn in every state, and
 * a table without rows (loading, unreadable, no account, all filtered out)
 * holds the model's `placeholder` in its body.
 *
 * Manual refresh (AL11b): each row with a limit source has a Refresh button in
 * its detail, and the toolbar a "Refresh all". A button that cannot be used
 * now is `aria-disabled`, not `disabled`, so it keeps keyboard focus.
 *
 * Accessibility: the table has column headers; each row's account name is
 * the accordion's toggle, a button with `aria-expanded` and `aria-controls`
 * that Enter and Space operate; each bar and meter is a `role="meter"` with
 * its value in words; the status is spelled out beside every color.
 */

import { createEffect, createMemo, createSignal, For, Show, type JSX } from 'solid-js';
import { format, t, tn, verbatim, type Msg } from '@agent-harbor/webui-shared/l10n';

import type {
  AccountCardModel,
  AccountLimitsFilters,
  AccountLimitsLiveMode,
  AccountLimitsSortMode,
  AccountStateFilter,
  CredentialDeviceModel,
  DashboardModel,
  LimitBarModel,
  NoFiveHourCapModel,
  LimitEtaState,
  LimitTone,
  PaceTone,
  ProviderGroupModel,
  ProviderMarkModel,
  RefreshAllModel,
  RefreshButtonModel,
  RefreshTone,
  TablePlaceholderKind,
  TablePlaceholderModel,
  WindowFreshness,
  WindowMeterModel,
  AccountGuidanceModel,
} from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';
import { SORT_OPTIONS } from '@agent-harbor/webui-shared/viewmodel/account-limits-vm';
import type { UrgencySeverity } from '@agent-harbor/webui-shared/viewmodel/credentials-vm';
import { SESSION_CARD_SURFACE } from '@agent-harbor/webui-shared/components/task-feed/session/SessionCardView';

// =============================================================================
// Props
// =============================================================================

/** How the page currently receives updates. */
export type LiveMode = AccountLimitsLiveMode;

export interface AccountLimitsDashboardProps {
  model: DashboardModel;
  sort: AccountLimitsSortMode;
  onSortChange: (sort: AccountLimitsSortMode) => void;
  filters: AccountLimitsFilters;
  onFiltersChange: (filters: AccountLimitsFilters) => void;
  live: LiveMode;
  /**
   * The account a link opened the page on (`#<account_id>`, from the
   * Credentials page): its row is marked and opened, and the route scrolls
   * to it.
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

/** The number of columns of the table, which the detail row spans. */
const COLUMN_COUNT = 6;

// =============================================================================
// Design-token mappings (view layer only)
// =============================================================================

const TONE_BAR: Record<LimitTone, string> = {
  ok: 'bg-status-success',
  warning: 'bg-status-warning',
  limited: 'bg-status-error',
  unknown: 'bg-status-neutral',
};

/** A dense bar's fill: under ideal burn green, over amber, depleted red. */
const PACE_FILL: Record<PaceTone, string> = {
  under: 'bg-status-success',
  over: 'bg-status-warning',
  depleted: 'bg-status-error',
  unknown: 'bg-status-neutral',
};

/** The hover text of an ETA the window cannot give (`unknown`): nothing is printed. */
const NO_ETA_TITLE: Msg = t`No ETA: this window's share, reset or length is not known`;

/** The ETA phrase under a bar (AL44): amber when the limit comes before the reset. */
const ETA_TEXT: Record<LimitEtaState, string> = {
  exhausts_at: 'font-medium text-status-warning',
  not_before_reset: 'text-muted',
  limited: 'font-medium text-status-error',
  idle: 'text-muted',
  unknown: 'text-muted',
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

const STATE_FILTERS: Array<{ value: AccountStateFilter; label: Msg }> = [
  { value: 'all', label: t`All states` },
  { value: 'available', label: t({ ctx: 'account state' })`Available` },
  { value: 'limited', label: t({ ctx: 'account state' })`Limited` },
  { value: 'signed_out', label: t({ ctx: 'account state' })`Signed out` },
  { value: 'stale', label: t({ ctx: 'account state' })`Stale` },
];

const LIVE_LABEL: Record<LiveMode, Msg> = {
  connecting: t`Connecting…`,
  live: t({ ctx: 'live updates' })`Live`,
  polling: t`Updating every 60 s`,
};

/** A window meter's status badge: the tone's name, in words. */
const TONE_LABEL: Record<LimitTone, Msg> = {
  ok: t({ ctx: 'limit status' })`ok`,
  warning: t({ ctx: 'limit status' })`warning`,
  limited: t({ ctx: 'limit status' })`limited`,
  unknown: t({ ctx: 'limit status' })`unknown`,
};

/** A meter's accessible name: its window's label and "used". */
function usedName(label: string): Msg {
  return t({
    comment: 'label: a limit window, e.g. "5h limit"; names a usage meter',
  })`${label} used`;
}

/** A DOM-safe id fragment for an account id (`claude:work-a` → `claude-work-a`). */
function testIdOf(accountId: string): string {
  return accountId.replace(/[^A-Za-z0-9_-]/g, '-');
}

/**
 * `For` keyed by a string key instead of by object identity.
 *
 * The route rebuilds the whole render model every second so the countdowns
 * tick, which gives every group, row, meter and expiry row a new object each
 * time. Solid's `For` keys by identity, so it would tear down and recreate
 * every row's DOM once a second: an open accordion or "N more devices" would
 * snap shut, keyboard focus inside a row would be lost, and assistive
 * technology would see the meters replaced. Keying by `keyOf` (the account
 * id, the window key, …) keeps each node and updates its text in place; a
 * change of order (an SSE update re-sorting the table) moves the existing
 * nodes.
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

/** The short name of the 5-hour window, before the time to its reset. */
const FIVE_HOUR_SHORT: Msg = t({
  comment: 'short for "5-hour window", before the time to its reset',
})`5h`;

/** The 5-hour limit's name (its bar's and its column's). */
const FIVE_HOUR_LIMIT: Msg = t`5h limit`;

// The messages over the render model's values. Each binds its values to bare
// identifiers, which is what a message placeholder takes.

function bankedTitle(banked: {
  age: string;
  source: string;
  stale: boolean;
  confirmed: boolean;
}): Msg {
  const { age, source } = banked;
  if (banked.stale && !banked.confirmed)
    return t({
      comment: 'age: how long ago, e.g. "5m ago"; source: where the count was read',
    })`As of ${age} via ${source}, stale, unconfirmed mapping`;
  if (banked.stale)
    return t({
      comment: 'age: how long ago, e.g. "5m ago"; source: where the count was read',
    })`As of ${age} via ${source}, stale`;
  if (!banked.confirmed)
    return t({
      comment: 'age: how long ago, e.g. "5m ago"; source: where the count was read',
    })`As of ${age} via ${source}, unconfirmed mapping`;
  return t({
    comment: 'age: how long ago, e.g. "5m ago"; source: where the count was read',
  })`As of ${age} via ${source}`;
}

function bankedAsOf(banked: { age: string; stale: boolean; confirmed: boolean }): Msg {
  const { age } = banked;
  if (banked.stale && !banked.confirmed)
    return t({
      comment: 'age: how long ago the reset count was read',
    })`(as of ${age}, stale, unconfirmed)`;
  if (banked.stale)
    return t({ comment: 'age: how long ago the reset count was read' })`(as of ${age}, stale)`;
  if (!banked.confirmed)
    return t({
      comment: 'age: how long ago the reset count was read',
    })`(as of ${age}, unconfirmed)`;
  return t({ comment: 'age: how long ago the reset count was read' })`(as of ${age})`;
}

function newestReading(observedAt: string, source: string): Msg {
  return t({
    comment: 'observedAt: when the reading was taken; source: where it was read',
  })`Newest reading ${observedAt} via ${source}`;
}

function resetAtTitle(clock: string): Msg {
  return t({ comment: 'clock: the clock time of the reset' })`Reset at ${clock}`;
}

function atClock(clock: string): Msg {
  return t({
    comment: 'clock: the clock time of the reset, after the time left to it',
  })`at ${clock}`;
}

function planLine(tier: string): Msg {
  return t({ comment: 'tier: the subscription plan, e.g. Max' })`Plan: ${tier}`;
}

function verifiedLine(when: string): Msg {
  return t({
    comment: 'when: how long ago the credential was last verified, e.g. "2h ago"',
  })`Verified ${when}`;
}

function paceLine(weekly: boolean, pacing: string): Msg {
  return weekly
    ? t({ comment: 'pacing: the weekly pacing verdict, e.g. "on pace"' })`Pace: ${pacing}`
    : t({ comment: 'pacing: the 5-hour pacing verdict, e.g. "on pace"' })`5h pace: ${pacing}`;
}

function fromLine(source: string, age: string): Msg {
  return t({
    comment: 'source: where the reading came from; age: how long ago, e.g. "5m ago"',
  })`From ${source}, ${age}`;
}

function softHardLine(soft: string, hard: string): Msg {
  return t({
    comment: 'soft and hard: the soft and hard expiry of the credential, in words',
  })`Soft: ${soft} · Hard: ${hard}`;
}

function moreDevices(count: number): Msg {
  return tn('{$count} more device', '{$count} more devices', { count });
}

function dismissName(title: string): Msg {
  return t({ comment: 'title: the guidance note being dismissed' })`Dismiss: ${title}`;
}

function oneSubscriptionFor(surfaces: string): Msg {
  return t({
    comment: 'surfaces: the comma-separated products the subscription covers',
  })`One subscription for: ${surfaces}`;
}

function shownOf(shown: number, total: number): Msg {
  return tn('{$shown} of {$total} account', '{$shown} of {$total} accounts', { total, shown });
}

// =============================================================================
// The dense row's cells
// =============================================================================

/**
 * The provider's icon (AL44): a rounded monogram badge in the provider's hue,
 * never a logo. Its accessible name and hover text are the provider's label;
 * a provider without a mark gets a neutral grey badge. The hue is set inline
 * (an HSL value of the view model's, not a design token), at a lightness that
 * keeps white text legible on light and dark themes alike.
 */
function ProviderIcon(props: { mark: ProviderMarkModel; testId: string }) {
  return (
    <span
      role="img"
      aria-label={props.mark.label}
      title={props.mark.label}
      class="inline-flex h-5 w-5 shrink-0 items-center justify-center rounded-md text-[9px] leading-none font-bold tracking-tight text-white"
      classList={{ 'bg-status-neutral': props.mark.hue === null }}
      style={
        props.mark.hue === null ? {} : { 'background-color': `hsl(${props.mark.hue} 55% 40%)` }
      }
      data-testid={props.testId}
      data-known={props.mark.hue === null ? 'false' : 'true'}
    >
      <span aria-hidden="true">{props.mark.monogram}</span>
    </span>
  );
}

/**
 * A 5-hour or weekly limit bar: the used share and the ideal-burn marker at
 * the elapsed share of the window, with the window's ETA to its limit under
 * it (AL44). No percentage is printed (the bar shows the consumption); the
 * share is the meter's `aria-valuenow`, value text and hover text, and the
 * row detail prints it. Each missing field has its placeholder in the same
 * cell (spec § WebUI dashboard, "One adaptive layout"): a dash, named for
 * assistive technology and on hover, when the account has no such window,
 * and an empty ETA line named "No ETA" when the window states no share,
 * reset or length (an older server's account included: the ETA is
 * evaluated from `windows`, never read from `limit_eta` alone). A window
 * whose reset passed since it was last read (AL51) holds its reset time
 * only ("reset at 14:05"), named "5h limit reset at 14:05; not read since".
 */
function LimitBar(props: {
  bar: LimitBarModel | null;
  label: Msg;
  testId: string;
  /**
   * AL48: the account has no 5-hour limit. The cell holds "No 5h cap" in
   * place of the bar: no meter, no ideal-burn marker, no share and no ETA
   * (spec § "Accounts with no 5-hour limit", "The cell, on every surface").
   */
  noCap?: NoFiveHourCapModel | null;
}) {
  const noWindow = (): Msg => {
    const label = format(props.label);
    return t({
      comment: 'label: "5h limit" or "weekly limit"; the account reports no such window',
    })`No ${label} window reported`;
  };
  return (
    <Show
      when={props.bar}
      fallback={
        <Show
          when={props.noCap}
          fallback={
            <span
              class="text-muted"
              title={format(noWindow())}
              data-testid={`${props.testId}-none`}
            >
              <span aria-hidden="true">—</span>
              <span class="sr-only">{format(noWindow())}</span>
            </span>
          }
        >
          {noCap => (
            <span
              class="whitespace-nowrap text-[11px] text-secondary"
              role="img"
              aria-label={noCap().title}
              title={noCap().title}
              data-testid={`${props.testId}-no-cap`}
            >
              <span aria-hidden="true">{noCap().label}</span>
            </span>
          )}
        </Show>
      }
    >
      {bar => (
        <Show
          when={bar().kind === 'bar'}
          fallback={
            // AL51 (Open Question 23, Option B): a rolled-over window is its
            // reset time only: no meter, no dashed track, no marker, no ETA.
            <span
              class="whitespace-nowrap text-[11px] text-secondary"
              role="img"
              aria-label={bar().description}
              title={bar().description}
              data-testid={`${props.testId}-reset`}
            >
              <span aria-hidden="true">{bar().resetLabel}</span>
            </span>
          }
        >
          <div
            class="flex w-28 flex-col gap-1"
            data-testid={props.testId}
            data-pace={bar().pace}
            title={bar().description}
          >
            <div
              role="meter"
              aria-label={format(usedName(bar().label))}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={bar().percent ?? undefined}
              aria-valuetext={bar().description}
              class="relative h-1.5 w-full overflow-hidden rounded-full bg-surface-inset ring-1 ring-bdr-subtle rtl:-scale-x-100"
              data-testid={`${props.testId}-meter`}
              dir="ltr"
            >
              <Show when={bar().percent !== null}>
                <div
                  class={`h-full rounded-full ${PACE_FILL[bar().pace]}`}
                  data-testid={`${props.testId}-fill`}
                  style={{ width: `${bar().percent ?? 0}%` }}
                />
              </Show>
              <Show when={bar().expectedPercent !== null}>
                <div
                  aria-hidden="true"
                  class="absolute inset-y-0 w-px -translate-x-1/2 bg-text-heading"
                  data-testid={`${props.testId}-marker`}
                  // A physical offset inside a track laid out left to right and
                  // mirrored as a whole for right-to-left locales (the meter
                  // above), so the fill and the marker mirror together.
                  style={{ left: `${bar().expectedPercent ?? 0}%` }}
                />
              </Show>
            </div>
            <span
              class={`truncate text-[10px] leading-none ${ETA_TEXT[bar().eta?.state ?? 'unknown']}`}
              title={bar().eta?.title ?? format(NO_ETA_TITLE)}
              data-testid={`${props.testId}-eta`}
              data-state={bar().eta?.state ?? 'unknown'}
            >
              {bar().eta?.label ?? <span class="sr-only">{format(t`No ETA`)}</span>}
            </span>
          </div>
        </Show>
      )}
    </Show>
  );
}

/**
 * One compact time to a reset, the clock time on hover. The bar is read
 * through an accessor, inside a non-keyed `Show`, so the one-second rebuild
 * updates the same element's text and title in place: an element replaced
 * every second would drop the hover tooltip it carries.
 */
function ResetEntry(props: { bar: () => LimitBarModel | null; short: Msg; testId: string }) {
  return (
    <Show when={props.bar()?.resetIn}>
      {resetIn => {
        const resetAt = () => props.bar()?.resetAt;
        const resetsAt = (at: string): Msg => {
          const label = props.bar()?.label ?? '';
          return t({
            comment: 'label: a limit window, e.g. "5h limit"; at: the clock time of its reset',
          })`${label} resets at ${at}`;
        };
        return (
          <span
            class="whitespace-nowrap"
            title={resetAt() ? format(resetsAt(resetAt()!)) : undefined}
            data-testid={props.testId}
          >
            <span class="text-muted">{format(props.short)}</span> {resetIn()}
          </span>
        );
      }}
    </Show>
  );
}

/**
 * The compact times to the 5-hour and weekly resets, the clock time on hover.
 * AL48: an account with no 5-hour limit has a dash on the 5-hour side, named
 * as its 5h cell is: an absent limit has no reset.
 */
function ResetTimes(props: { card: AccountCardModel; testId: string }) {
  return (
    <div class="flex flex-col font-mono text-[11px] text-primary tabular-nums">
      <Show
        when={props.card.noFiveHourCap}
        fallback={
          <ResetEntry
            bar={() => props.card.fiveHour}
            short={FIVE_HOUR_SHORT}
            testId={`${props.testId}-rolling_5h`}
          />
        }
      >
        {noCap => (
          <span
            class="whitespace-nowrap"
            title={noCap().title}
            data-testid={`${props.testId}-rolling_5h-no-cap`}
          >
            <span class="text-muted">{format(FIVE_HOUR_SHORT)}</span>{' '}
            <span aria-hidden="true">—</span>
            <span class="sr-only">{noCap().title}</span>
          </span>
        )}
      </Show>
      <ResetEntry
        bar={() => props.card.weekly}
        short={t({ comment: 'short for "weekly", before the time to the weekly reset' })`wk`}
        testId={`${props.testId}-weekly`}
      />
      <Show
        when={
          !props.card.noFiveHourCap && !props.card.fiveHour?.resetIn && !props.card.weekly?.resetIn
        }
      >
        <span
          class="text-muted"
          title={format(t`No reset time reported`)}
          data-testid={`${props.testId}-none`}
        >
          <span aria-hidden="true">—</span>
          <span class="sr-only">{format(t`No reset time reported`)}</span>
        </span>
      </Show>
    </div>
  );
}

/**
 * The "Resets" column (the bankable resets of AL27, renamed by AL44): the
 * count (`3 banked`, `0 banked`, `1 available`, `next: 18:00`), marked when
 * stale or unconfirmed; a greyed dash for a provider without the feature, and
 * a plain dash for an account whose provider has it but whose count was not
 * observed yet. The test ids keep the AL27 word.
 */
function BankableCell(props: { card: AccountCardModel; testId: string }) {
  return (
    <Show
      when={props.card.bankableResets}
      fallback={
        <Show
          when={props.card.bankableSupported}
          fallback={
            <span
              class="text-muted opacity-60"
              title={format(t`This provider reports no reset count`)}
              data-testid={props.testId}
              data-supported="false"
            >
              —
            </span>
          }
        >
          <span
            class="text-muted"
            title={format(t`No reset count observed yet`)}
            data-testid={props.testId}
            data-supported="true"
            data-observed="false"
          >
            —
          </span>
        </Show>
      }
    >
      {banked => (
        <span
          class={`whitespace-nowrap font-mono text-[11px] ${
            banked().count > 0 ? 'text-primary' : 'text-secondary'
          }`}
          title={format(bankedTitle(banked()))}
          data-testid={props.testId}
          data-supported="true"
          data-count={banked().count}
          data-confirmed={banked().confirmed ? 'true' : 'false'}
          data-stale={banked().stale ? 'true' : undefined}
        >
          {banked().label}
          <Show when={!banked().confirmed}>
            <span class="ms-0.5 text-status-warning" aria-hidden="true">
              ?
            </span>
            <span class="sr-only"> {format(t`(unconfirmed)`)}</span>
          </Show>
          <Show when={banked().stale}>
            <span class="ms-1 text-status-warning">
              {format(t({ ctx: 'reading freshness' })`stale`)}
            </span>
          </Show>
        </span>
      )}
    </Show>
  );
}

/** How fresh the account's newest reading is, its source, and a refresh in flight. */
function LivenessDot(props: { card: AccountCardModel }) {
  const freshness = () => props.card.provenance?.freshness ?? 'stale';
  return (
    <span
      aria-hidden="true"
      class={`inline-block h-1.5 w-1.5 shrink-0 rounded-full ${
        props.card.refreshing !== null
          ? 'animate-pulse bg-brand-primary'
          : props.card.provenance === null
            ? 'bg-status-neutral'
            : TONE_BAR[FRESHNESS_TONE[freshness()]]
      }`}
    />
  );
}

/** The freshness word's color: a stale reading stands out, a fresh one does not. */
const FRESHNESS_TEXT: Record<WindowFreshness, string> = {
  fresh: 'text-muted',
  held: 'text-status-error',
  stale: 'font-medium text-status-warning',
  rolled_over: 'text-muted',
};

/**
 * The row's Data cell: how fresh the newest reading is (the word colored for
 * a stale one), its age and source, "Refreshing…" while a refresh runs, and
 * under it the row's word on a manual refresh (AL44: `queued`, or why the
 * account was not refreshed, the full sentence on hover).
 */
function LivenessCell(props: { card: AccountCardModel; testId: string }) {
  return (
    <div
      class="flex flex-col gap-0.5 text-[11px] text-muted"
      data-testid={`account-limits-liveness-${props.testId}`}
      data-freshness={props.card.provenance?.freshness ?? undefined}
      data-refreshing={props.card.refreshing !== null ? 'true' : undefined}
    >
      <span class="flex items-center gap-1.5">
        <LivenessDot card={props.card} />
        <Show
          when={props.card.refreshing === null}
          fallback={<span class="text-secondary">{format(t`Refreshing…`)}</span>}
        >
          <Show when={props.card.provenance} fallback={<span>{format(t`no data`)}</span>}>
            {provenance => (
              <span
                class="whitespace-nowrap"
                title={format(newestReading(provenance().observedAt, provenance().source))}
              >
                <span class={FRESHNESS_TEXT[provenance().freshness]}>
                  {provenance().freshnessLabel}
                </span>{' '}
                · {provenance().age}
                <span class="hidden lg:inline"> · {provenance().source}</span>
              </span>
            )}
          </Show>
        </Show>
      </span>
      <Show when={props.card.rowRefreshNote}>
        {note => (
          <span
            class={`truncate ps-3 ${REFRESH_TONE_TEXT[note().tone]}`}
            title={note().title}
            data-testid={`account-limits-row-refresh-${props.testId}`}
            data-tone={note().tone}
          >
            <Show when={note().text !== 'queued'}>
              <span class="sr-only">{format(t`Not refreshed:`)} </span>
            </Show>
            {note().text}
          </span>
        )}
      </Show>
    </div>
  );
}

// =============================================================================
// The detail (accordion panel)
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
        <span class="font-medium text-primary">
          {props.meter.label}
          <Show when={props.meter.display === 'meter'}>
            <span
              class={`ms-1.5 rounded border px-1 py-px text-[10px] font-medium ${TONE_BADGE[props.meter.tone]}`}
              data-testid={`${testId()}-status`}
            >
              {format(TONE_LABEL[props.meter.tone] ?? verbatim(props.meter.tone))}
            </span>
          </Show>
        </span>
        <Show when={props.meter.display === 'balance'}>
          <span class="font-mono text-primary" data-testid={`${testId()}-balance`}>
            {props.meter.balanceLabel}
          </span>
        </Show>
        <Show when={props.meter.display === 'meter'}>
          <span class="font-mono text-primary" data-testid={`${testId()}-percent`}>
            {props.meter.percentLabel}
            <Show when={props.meter.usedLabel}>
              <span class="ms-1 text-muted">({props.meter.usedLabel})</span>
            </Show>
          </span>
        </Show>
      </div>
      <Show when={props.meter.display === 'meter'}>
        <div
          role="meter"
          aria-label={format(usedName(props.meter.label))}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={props.meter.barPercent ?? undefined}
          aria-valuetext={props.meter.percentLabel}
          class="h-1.5 w-full overflow-hidden rounded-full bg-surface-inset ring-1 ring-bdr-subtle"
        >
          <Show when={props.meter.barPercent !== null}>
            <div
              class={`h-full rounded-full ${TONE_BAR[props.meter.tone]}`}
              style={{ width: `${props.meter.barPercent ?? 0}%` }}
            />
          </Show>
        </div>
      </Show>
      <Show when={props.meter.resetLabel}>
        <p class="flex flex-wrap gap-x-2 text-[11px]">
          <span
            class={props.meter.freshness === 'held' ? 'text-status-error' : 'text-muted'}
            title={
              props.meter.resetClock ? format(resetAtTitle(props.meter.resetClock)) : undefined
            }
            data-testid={`${testId()}-reset`}
          >
            {props.meter.resetLabel}
          </span>
          <Show when={props.meter.resetClock}>
            <span class="text-muted" data-testid={`${testId()}-reset-at`}>
              {format(atClock(props.meter.resetClock!))}
            </span>
          </Show>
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
        <Show when={props.device.planTier}>{tier => <span>{format(planLine(tier()))}</span>}</Show>
        <Show when={props.device.lastVerifiedLabel}>
          {when => <span>{format(verifiedLine(when()))}</span>}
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
                  title={row().at ?? undefined}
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
        <ul class="flex flex-wrap gap-1.5" aria-label={format(t`Enrolled sign-in factors`)}>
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
 * A row's Refresh button and its outcome line. The line is always rendered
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

/** Everything about one account that does not fit its row (the accordion panel). */
function AccountDetail(props: {
  card: AccountCardModel;
  testId: string;
  onRefresh?: ((accountId: string) => void) | undefined;
}) {
  const testId = () => props.testId;
  return (
    <div class="grid grid-cols-1 gap-x-8 gap-y-4 px-4 py-3 md:grid-cols-2">
      <div class="space-y-3">
        <p class="flex items-center gap-2 text-xs">
          <span
            class={`shrink-0 rounded-full border px-2 py-0.5 text-[11px] font-medium ${TONE_BADGE[props.card.availability.tone]}`}
            data-testid={`account-limits-availability-${testId()}`}
            data-state={props.card.availability.state}
          >
            {props.card.availability.label}
          </span>
          <span
            class="text-secondary"
            data-testid={`account-limits-pacing-${testId()}`}
            data-state={props.card.pacing.state}
          >
            {format(paceLine(props.card.pacing.basis === 'weekly', props.card.pacingLabel))}
          </span>
        </p>
        {/* MAS-AREQ7: the weekly reset and the unspent share. */}
        <div
          class="space-y-0.5 text-xs text-secondary"
          data-testid={`account-limits-expiry-${testId()}`}
          data-bucket={props.card.expiry.weekly?.bucket ?? 'unknown'}
        >
          <p data-testid={`account-limits-expiry-weekly-${testId()}`}>
            {props.card.expiry.weeklyResetLabel}, {props.card.expiry.unspentLabel}
          </p>
          {/* EWS10: whether the weekly-reset ordering decided the latest binding, and
              its reason; nothing when the answer carries no `latest_binding`. */}
          <Show when={props.card.expiry.binding}>
            {binding => (
              <p
                data-testid={`account-limits-binding-${testId()}`}
                data-ordering-decided={binding().orderingDecided ? 'true' : 'false'}
              >
                <Show when={binding().orderingLabel}>
                  {label => (
                    <>
                      <span
                        class="font-medium text-primary"
                        data-testid={`account-limits-binding-ordering-${testId()}`}
                      >
                        {label()}
                      </span>
                      {', '}
                    </>
                  )}
                </Show>
                <span data-testid={`account-limits-binding-reason-${testId()}`}>
                  {binding().reasonLabel}
                </span>
              </p>
            )}
          </Show>
        </div>
        {/* AL48: the 5-hour limit's verdict and its evidence. */}
        <Show when={props.card.fiveHourLimitNote}>
          {note => (
            <p
              class="text-xs text-secondary"
              data-testid={`account-limits-five-hour-limit-${testId()}`}
            >
              {note()}
            </p>
          )}
        </Show>

        <Show when={props.card.noLimitSource}>
          <p
            class="rounded-md border border-dashed border-bdr px-3 py-2 text-xs text-secondary"
            data-testid={`account-limits-no-source-${testId()}`}
          >
            {format(t`No limit source: this provider exposes no usage limits to read.`)}
          </p>
        </Show>
        <Show when={props.card.noObservations}>
          <p
            class="rounded-md border border-dashed border-bdr px-3 py-2 text-xs text-secondary"
            data-testid={`account-limits-no-windows-${testId()}`}
          >
            {format(
              t`No limit observed yet. Limits appear after the account's next request through Agent Harbor.`,
            )}
          </p>
        </Show>

        <Show when={props.card.meters.length > 0}>
          <div class="space-y-3">
            <KeyedFor each={props.card.meters} keyOf={meter => meter.key}>
              {meter => <Meter meter={meter()} accountTestId={testId()} />}
            </KeyedFor>
          </div>
        </Show>

        {/* AL27: the account's bankable resets, with their as-of time and mapping. */}
        <Show when={props.card.bankableResets}>
          {banked => (
            <p
              class="flex items-baseline justify-between gap-2 text-xs"
              data-testid={`account-limits-banked-resets-${testId()}`}
              data-count={banked().count}
              data-stale={banked().stale ? 'true' : undefined}
              data-confirmed={banked().confirmed ? 'true' : 'false'}
            >
              <span class="font-medium text-primary">{format(t`Resets`)}</span>
              <span class="font-mono text-primary">
                {banked().label}
                <span class="ms-1 text-muted">{format(bankedAsOf(banked()))}</span>
              </span>
            </p>
          )}
        </Show>
      </div>

      <div class="space-y-2">
        <Show when={props.card.provenance}>
          {provenance => (
            <p
              class="flex flex-wrap items-center gap-x-2 gap-y-1 text-[11px] text-muted"
              data-testid={`account-limits-provenance-${testId()}`}
            >
              <span title={provenance().observedAt}>
                {format(fromLine(provenance().source, provenance().age))}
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
              <span class="font-mono" dir="ltr">
                {provenance().deviceId}
              </span>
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
            <p
              class="text-[11px] text-muted"
              data-testid={`account-limits-refresh-note-${testId()}`}
            >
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

        <section class="border-t border-bdr pt-2" aria-label={format(t`Credential`)}>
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
                  {format(softHardLine(summary().softLabel, summary().hardLabel))}
                </span>
              </p>
            )}
          </Show>
          <Show
            when={props.card.credential}
            fallback={
              <p
                class="text-xs text-muted"
                data-testid={`account-limits-no-credential-${testId()}`}
              >
                {format(t`Credential expiry not recorded yet.`)}
              </p>
            }
          >
            {device => <CredentialFacts device={device()} accountTestId={testId()} />}
          </Show>
          <Show when={props.card.otherDevices.length > 0}>
            <details class="mt-2 text-xs">
              <summary class="cursor-pointer text-secondary hover:text-heading">
                {format(moreDevices(props.card.otherDevices.length))}
              </summary>
              <div class="mt-2 space-y-3">
                <KeyedFor each={props.card.otherDevices} keyOf={device => device.deviceId}>
                  {device => (
                    <div>
                      <p class="mb-1 font-mono text-[11px] text-muted" dir="ltr">
                        {device().deviceId}
                      </p>
                      <CredentialFacts device={device()} accountTestId={testId()} />
                    </div>
                  )}
                </KeyedFor>
              </div>
            </details>
          </Show>
        </section>
      </div>
    </div>
  );
}

// =============================================================================
// One account: its row and its detail
// =============================================================================

/**
 * One account's `<tbody>`: the dense row and the detail row under it. The
 * `<tbody>` keeps the AL5 card's test id, fragment id and focus mark, so a
 * link from the Credentials page (`#<account_id>`) still lands on it.
 */
const GUIDANCE_TONE_CLASS: Record<AccountGuidanceModel['tone'], string> = {
  error: 'border-status-error/40 bg-status-error/5',
  warning: 'border-status-warning/40 bg-status-warning/5',
  info: 'border-bdr bg-surface-inset/40',
};

/**
 * Where dismissed guidance is remembered, per viewer: `{ <account id>: <kind> }`.
 * Keyed by kind, so a different problem on the same account shows again.
 * Browser storage may be unavailable (private window, blocked site data); the
 * note then simply shows until dismissed in this page view.
 */
const GUIDANCE_DISMISSED_KEY = 'ah.account-limits.dismissed-guidance';

function readDismissed(): Record<string, string> {
  try {
    const raw = globalThis.localStorage?.getItem(GUIDANCE_DISMISSED_KEY);
    const parsed: unknown = raw ? JSON.parse(raw) : {};
    return parsed !== null && typeof parsed === 'object' ? (parsed as Record<string, string>) : {};
  } catch {
    return {};
  }
}

function rememberDismissed(accountId: string, kind: string): void {
  try {
    const dismissed = readDismissed();
    dismissed[accountId] = kind;
    globalThis.localStorage?.setItem(GUIDANCE_DISMISSED_KEY, JSON.stringify(dismissed));
  } catch {
    // Storage unavailable: the dismissal lasts for this page view only.
  }
}

/**
 * The row's guidance (G3): re-authenticate, update Agent Harbor, or why no
 * limits show. Always visible under the row, never replacing its readings,
 * and dismissible.
 */
function GuidanceRow(props: { card: AccountCardModel; testId: string }) {
  const [dismissed, setDismissed] = createSignal(readDismissed()[props.card.accountId] ?? null);
  const guidance = () => {
    const current = props.card.guidance;
    return current !== null && current.kind !== dismissed() ? current : null;
  };
  return (
    <Show when={guidance()}>
      {shown => (
        <tr data-testid={`account-limits-guidance-${props.testId}`} data-kind={shown().kind}>
          <td colSpan={COLUMN_COUNT} class="px-2 pb-1.5">
            <div
              role={shown().tone === 'error' ? 'alert' : 'status'}
              class={`flex items-start gap-2 rounded-md border px-3 py-2 text-xs ${GUIDANCE_TONE_CLASS[shown().tone]}`}
            >
              <div class="min-w-0 flex-1 space-y-1">
                <p class="font-semibold text-heading">{shown().title}</p>
                <p class="text-secondary">{shown().text}</p>
                <Show when={shown().command}>
                  {command => (
                    <p>
                      <code
                        class="rounded bg-surface-inset px-1 font-mono text-[11px]"
                        dir="ltr"
                        data-testid={`account-limits-guidance-command-${props.testId}`}
                      >
                        {command()}
                      </code>
                    </p>
                  )}
                </Show>
                <Show when={shown().href}>
                  {href => (
                    <a
                      class="text-brand-primary underline"
                      href={href()}
                      target="_blank"
                      rel="noopener noreferrer"
                    >
                      {shown().hrefLabel ?? href()}
                    </a>
                  )}
                </Show>
              </div>
              <button
                type="button"
                class="shrink-0 rounded px-1 text-muted hover:text-primary"
                aria-label={format(dismissName(shown().title))}
                data-testid={`account-limits-guidance-dismiss-${props.testId}`}
                onClick={() => {
                  rememberDismissed(props.card.accountId, shown().kind);
                  setDismissed(shown().kind);
                }}
              >
                ×
              </button>
            </div>
          </td>
        </tr>
      )}
    </Show>
  );
}

function AccountRow(props: {
  card: AccountCardModel;
  focused: boolean;
  open: boolean;
  onToggle: () => void;
  onRefresh?: ((accountId: string) => void) | undefined;
}) {
  const testId = () => testIdOf(props.card.accountId);
  const detailId = () => `account-limits-detail-${testId()}`;
  return (
    <tbody
      // The fragment target of `/portal/account-limits#<account_id>`.
      id={props.card.accountId}
      tabIndex={-1}
      class="border-b border-bdr last:border-b-0"
      data-focused={props.focused ? 'true' : undefined}
      data-open={props.open ? 'true' : undefined}
      data-testid={`account-limits-card-${testId()}`}
      data-account-id={props.card.accountId}
      aria-labelledby={`account-limits-title-${testId()}`}
    >
      <tr
        class={`align-middle transition-colors hover:bg-surface-hover ${
          props.focused
            ? 'bg-brand-primary/10 shadow-[inset_0_0_0_1px_var(--brand-primary)]'
            : props.open
              ? 'bg-surface-hover'
              : ''
        }`}
        data-testid={`account-limits-row-${testId()}`}
      >
        <th scope="row" class="px-3 py-2 text-start font-normal">
          <button
            type="button"
            class="flex w-full min-w-0 items-center gap-2 rounded-sm text-start focus-ring"
            aria-expanded={props.open ? 'true' : 'false'}
            aria-controls={detailId()}
            data-testid={`account-limits-toggle-${testId()}`}
            // Enter and Space toggle here rather than through the browser's
            // synthesized click, so every input path behaves the same. The
            // prevented default is what keeps the browser from also
            // synthesizing that click (on keydown for Enter, keyup for
            // Space); the click handler serves the pointer.
            onKeyDown={event => {
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                props.onToggle();
              }
            }}
            onKeyUp={event => {
              if (event.key === ' ') event.preventDefault();
            }}
            onClick={() => props.onToggle()}
          >
            <span
              aria-hidden="true"
              class={`w-2 shrink-0 text-[9px] text-muted transition-transform ${props.open ? 'rotate-90' : 'rtl:-scale-x-100'}`}
            >
              ▶
            </span>
            {/* AL44: the provider's icon replaces its label to save width. */}
            <ProviderIcon
              mark={props.card.providerMark}
              testId={`account-limits-provider-icon-${testId()}`}
            />
            <span class="min-w-0">
              <span
                id={`account-limits-title-${testId()}`}
                class="block truncate text-xs font-semibold text-heading"
              >
                {props.card.name}
              </span>
              <span class="mt-0.5 hidden truncate text-[11px] text-muted sm:block">
                <span
                  class="me-1 rounded-sm border border-bdr bg-surface-inset px-1 font-mono text-[10px] text-secondary"
                  data-testid={`account-limits-provider-${testId()}`}
                >
                  {props.card.agent}
                </span>
                {/* AL31: the plan as the subscription model reads it (an
                    unknown tier verbatim and marked); AL48: a Claude plan
                    by its renamed tier; else the raw plan. */}
                <Show
                  when={props.card.subscription}
                  fallback={
                    <Show
                      when={props.card.planLabel}
                      fallback={<Show when={props.card.planTier}>{props.card.planTier}</Show>}
                    >
                      {label => (
                        <span data-testid={`account-limits-plan-${testId()}`}>{label()}</span>
                      )}
                    </Show>
                  }
                >
                  {subscription => (
                    <span
                      data-testid={`account-limits-subscription-${testId()}`}
                      data-tier-unknown={subscription().tierUnknown ? 'true' : undefined}
                      title={
                        subscription().surfaceLabels.length > 0
                          ? format(oneSubscriptionFor(subscription().surfaceLabels.join(', ')))
                          : undefined
                      }
                    >
                      {subscription().label}
                    </span>
                  )}
                </Show>
              </span>
            </span>
            <span class="ms-auto md:hidden">
              <LivenessDot card={props.card} />
            </span>
          </button>
        </th>
        <td class="px-3 py-2">
          <LimitBar
            bar={props.card.fiveHour}
            label={FIVE_HOUR_LIMIT}
            testId={`account-limits-5h-${testId()}`}
            noCap={props.card.noFiveHourCap}
          />
        </td>
        <td class="px-3 py-2">
          <LimitBar
            bar={props.card.weekly}
            label={t`weekly limit`}
            testId={`account-limits-weekly-${testId()}`}
          />
        </td>
        <td class="px-3 py-2">
          <ResetTimes card={props.card} testId={`account-limits-reset-${testId()}`} />
        </td>
        <td class="px-3 py-2">
          <BankableCell card={props.card} testId={`account-limits-bankable-${testId()}`} />
        </td>
        <td class="hidden px-3 py-2 md:table-cell">
          <LivenessCell card={props.card} testId={testId()} />
        </td>
      </tr>
      <GuidanceRow card={props.card} testId={testId()} />
      <tr id={detailId()} hidden={!props.open} class="bg-surface-inset/40" data-testid={detailId()}>
        <td colSpan={COLUMN_COUNT} class="border-t border-bdr">
          <AccountDetail card={props.card} testId={testId()} onRefresh={props.onRefresh} />
        </td>
      </tr>
    </tbody>
  );
}

/** A sortable column header: a button that selects the column's order. */
function SortHeader(props: {
  label: Msg;
  sort: AccountLimitsSortMode;
  current: AccountLimitsSortMode;
  onSortChange: (sort: AccountLimitsSortMode) => void;
  class?: string;
}) {
  const active = () => props.current === props.sort;
  return (
    <th
      scope="col"
      class={`px-3 py-2 text-start font-semibold ${props.class ?? ''}`}
      aria-sort={active() ? 'ascending' : 'none'}
    >
      <button
        type="button"
        class={`inline-flex items-center gap-1 uppercase hover:text-heading ${
          active() ? 'text-heading' : ''
        }`}
        data-testid={`account-limits-sort-column-${props.sort}`}
        onClick={() => props.onSortChange(props.sort)}
      >
        {format(props.label)}
        <span aria-hidden="true" class={active() ? 'text-brand-primary' : 'invisible'}>
          ▾
        </span>
      </button>
    </th>
  );
}

/** The dense table's column headers, the same in every data state. */
function TableHead(props: {
  sort: AccountLimitsSortMode;
  onSortChange: (sort: AccountLimitsSortMode) => void;
}) {
  return (
    <thead class="border-b border-bdr bg-surface-inset text-[10px] tracking-wide text-muted">
      <tr>
        <SortHeader
          label={t`Account`}
          sort="alphabetical"
          current={props.sort}
          onSortChange={props.onSortChange}
        />
        <SortHeader
          label={t`5h limit`}
          sort="underutilization"
          current={props.sort}
          onSortChange={props.onSortChange}
        />
        <th scope="col" class="px-3 py-2 text-start font-semibold uppercase">
          {format(t`Weekly limit`)}
        </th>
        <SortHeader
          label={t`Resets in`}
          sort="nearest_reset"
          current={props.sort}
          onSortChange={props.onSortChange}
        />
        <th
          scope="col"
          class="px-3 py-2 text-start font-semibold uppercase"
          title={format(t`Rate-limit resets the provider lets you bank and spend`)}
          data-testid="account-limits-resets-header"
        >
          {format(t`Resets`)}
        </th>
        <th scope="col" class="hidden px-3 py-2 text-start font-semibold uppercase md:table-cell">
          {format(t({ ctx: 'column: how fresh the reading is' })`Data`)}
        </th>
      </tr>
    </thead>
  );
}

/**
 * The test id of each placeholder: the AL5 ones (`account-limits-loading`,
 * `account-limits-empty`, `account-limits-filtered-empty`) are kept, so
 * the page's and the e2e's assertions still find them.
 */
const PLACEHOLDER_TEST_ID: Record<TablePlaceholderKind, string> = {
  loading: 'account-limits-loading',
  unavailable: 'account-limits-unavailable',
  empty: 'account-limits-empty',
  filtered: 'account-limits-filtered-empty',
};

/** The group that carries the placeholder: the flat table's. */
function placeholderGroup(): ProviderGroupModel {
  return { provider: 'all', label: format(t`All accounts`), cards: [] };
}

/**
 * The table body when there is no row to show: one row spanning every
 * column, under the same headers as the accounts' rows. Its words are a
 * status region inside the cell (the cell keeps its table semantics), and
 * the body stays mounted while the placeholder changes kind (loading, then
 * empty or unavailable), so each change is announced in place.
 */
function PlaceholderBody(props: { placeholder: TablePlaceholderModel }) {
  return (
    <tbody data-testid="account-limits-placeholder" data-kind={props.placeholder.kind}>
      <tr>
        <td
          colSpan={COLUMN_COUNT}
          class="px-4 py-10 text-center"
          data-testid={PLACEHOLDER_TEST_ID[props.placeholder.kind]}
        >
          <div role="status" data-testid="account-limits-placeholder-status">
            <p class="text-sm text-secondary">{props.placeholder.title}</p>
            <Show when={props.placeholder.hint}>
              {hint => <p class="mt-1 text-xs text-muted">{hint()}</p>}
            </Show>
          </div>
        </td>
      </tr>
    </tbody>
  );
}

// =============================================================================
// Component
// =============================================================================

export const AccountLimitsDashboard = (props: AccountLimitsDashboardProps) => {
  // The one open row (single-open accordion). A link to an account opens its
  // row; the operator's toggles win after that.
  const [openAccountId, setOpenAccountId] = createSignal<string | null>(null);
  createEffect(() => {
    const focus = props.focusAccountId;
    if (focus) setOpenAccountId(focus);
  });
  const toggle = (accountId: string) =>
    setOpenAccountId(open => (open === accountId ? null : accountId));
  // The tables to draw: the model's groups, or, while there is no row to
  // show, the one flat table that carries the placeholder (the "By
  // provider" order has no group without accounts).
  const tableGroups = createMemo(() =>
    props.model.placeholder === null ? props.model.groups : [placeholderGroup()],
  );

  return (
    <div class="space-y-4" data-testid="account-limits-dashboard">
      <div class="flex flex-wrap items-center gap-3">
        <label class="flex items-center gap-2 text-xs text-secondary">
          <span>{format(t({ ctx: 'noun' })`Sort`)}</span>
          <select
            class="rounded-md border border-bdr bg-surface-card px-2 py-1.5 text-xs text-primary"
            data-testid="account-limits-sort"
            value={props.sort}
            onChange={event =>
              props.onSortChange(event.currentTarget.value as AccountLimitsSortMode)
            }
          >
            <For each={SORT_OPTIONS}>
              {option => <option value={option.value}>{option.label}</option>}
            </For>
          </select>
        </label>
        <label class="flex items-center gap-2 text-xs text-secondary">
          <span>{format(t`Provider`)}</span>
          <select
            class="rounded-md border border-bdr bg-surface-card px-2 py-1.5 text-xs text-primary"
            data-testid="account-limits-filter-provider"
            value={props.filters.provider}
            onChange={event =>
              props.onFiltersChange({ ...props.filters, provider: event.currentTarget.value })
            }
          >
            <option value="all">{format(t`All providers`)}</option>
            <KeyedFor each={props.model.providers} keyOf={option => option.provider}>
              {option => <option value={option().provider}>{option().label}</option>}
            </KeyedFor>
          </select>
        </label>
        <label class="flex items-center gap-2 text-xs text-secondary">
          <span>{format(t`State`)}</span>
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
              {option => <option value={option.value}>{format(option.label)}</option>}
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
          class="ms-auto flex items-center gap-1.5 text-xs text-muted"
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
          {format(LIVE_LABEL[props.live])}
          <Show when={props.model.shownAccounts !== props.model.totalAccounts}>
            <span>· {format(shownOf(props.model.shownAccounts, props.model.totalAccounts))}</span>
          </Show>
        </span>
      </div>

      {/*
        AL41: where the accounts come from. One status region, updated in
        place on a `view` event so a switch is announced: a quiet line for
        the hub's view and for a device without a hub, a warning banner (its
        border, background, glyph and words) for a local copy, which must
        never be mistaken for the hub's view.
      */}
      <div
        role="status"
        data-testid="account-limits-view"
        data-origin={props.model.viewLine.origin}
        data-tone={props.model.viewLine.tone}
        data-banner={props.model.viewLine.banner ? 'true' : 'false'}
        class={
          props.model.viewLine.banner
            ? 'flex items-start gap-2 rounded-lg border border-status-warning/40 bg-status-warning/10 px-3 py-2 text-sm font-medium text-status-warning'
            : 'text-xs text-secondary'
        }
      >
        <Show when={props.model.viewLine.banner}>
          <span aria-hidden="true" class="shrink-0">
            ⚠
          </span>
        </Show>
        <span data-testid="account-limits-view-text">{props.model.viewLine.text}</span>
      </div>

      {/* AL16, narrowed by AL41: this device's own readings are not reaching the hub. */}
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

      {/*
        One adaptive layout (spec § WebUI dashboard, "One adaptive layout";
        operator principle of 2026-11-02): the dense table with its column
        headers is drawn in every data state. With no row to show (loading,
        the list unreadable, no account, everything filtered out) one
        table's body holds the placeholder instead; there is no second
        layout, card list or bare message.
      */}
      <KeyedFor each={tableGroups()} keyOf={group => group.provider}>
        {group => (
          <section
            class="space-y-2"
            data-testid={`account-limits-group-${testIdOf(group().provider)}`}
            aria-label={group().label}
          >
            <Show when={props.sort === 'provider' && props.model.placeholder === null}>
              <h2 class="text-sm font-semibold text-heading">{group().label}</h2>
            </Show>
            <div class={`overflow-x-auto rounded-lg border ${SESSION_CARD_SURFACE}`}>
              <table
                class="w-full border-collapse text-xs"
                data-testid={`account-limits-table-${testIdOf(group().provider)}`}
              >
                <TableHead sort={props.sort} onSortChange={props.onSortChange} />
                <Show
                  when={props.model.placeholder}
                  fallback={
                    <KeyedFor each={group().cards} keyOf={card => card.accountId}>
                      {card => (
                        <AccountRow
                          card={card()}
                          focused={props.focusAccountId === card().accountId}
                          open={openAccountId() === card().accountId}
                          onToggle={() => toggle(card().accountId)}
                          onRefresh={props.onRefresh}
                        />
                      )}
                    </KeyedFor>
                  }
                >
                  {placeholder => <PlaceholderBody placeholder={placeholder()} />}
                </Show>
              </table>
            </div>
          </section>
        )}
      </KeyedFor>
    </div>
  );
};
