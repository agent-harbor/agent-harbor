/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The runway chip, the account popup and Switch Account (WPAR-AREQ3 and
 * WPAR-AREQ4 of specs/WebUI-PRD.md; SVSB-AREQ7 and § Account popup of
 * specs/Session-Viewer-Status-Bar.md; AL-AREQ13 of
 * specs/Account-Limits-Dashboard.md).
 *
 * The web counterpart of the TUI's `crates/ah-tui/src/view_model/account_popup.rs`
 * and `account_switch.rs`, which this file follows rule for rule: the rows, the
 * button states, the four forms of the cost line and the words of every
 * refusal are the TUI's. **The WebUI works out nothing of its own**: the fleet's
 * burn rate and the runway of each window arrive as the `runway` of each account
 * of `GET /api/v1/account-limits` (computed by the server), the alternates and
 * their headroom as `GET /api/v1/account-picker?agent=..&sessionId=..` serves
 * them, and the cost of the switch as the context breakdown endpoint serves it
 * (`ContextBreakdownVM.coldCost`). This module words what was served and counts
 * the time left to an absolute instant the server named against the viewer's
 * clock.
 *
 * **The session's account** is the one that served its latest request: the
 * `account` of the session's latest `llm_usage` record (the page hands each
 * event of the session's event stream to {@link AccountPopupVM.observe}), so the
 * chip follows an automatic or operator switch with the next request.
 *
 * **Requests.** {@link AccountPopupVM.refresh} reads the account limits when the
 * session's account becomes known and each time the page calls it (the page
 * calls it every {@link ACCOUNT_REFRESH_INTERVAL_MS}, the interval SVSB § Runway
 * states, `[status:proposed]` there); {@link AccountPopupVM.open} (the popup
 * opened) asks the limits again and then the alternates of the account's agent,
 * on one chain. A request that fails keeps the last answer the viewer holds, so
 * a hub that stops answering does not blank the chip; the popup says the hub did
 * not answer. This class holds no timer.
 *
 * **Architecture Pattern**: framework-free; the reads and the clock are injected,
 * so the class runs under plain unit tests.
 */

import {
  ApiClientError,
  readAccountSwitchFailure,
  type AccountLimitWindow,
  type AccountLimits,
  type AccountLimitsList,
  type AccountPickerItems,
  type AccountPickerQuery,
  type AccountRunway,
  type AccountSwitchFailure,
  type AccountSwitchRequest,
  type AccountSwitchResponse,
} from '@agent-harbor/rest-client';

import { format, t } from '../l10n';

import {
  AccountPickerVM,
  daysShort,
  formatSpanMs,
  hoursShort,
  lessThanAMinuteShort,
  minutesShort,
  noReadingLabel,
  type AccountPickerChoice,
} from './account-picker-vm.js';
import { formatColdCost, type ColdCost } from './context-breakdown-vm.js';

// =============================================================================
// Words
// =============================================================================

/** The interval at which the page reads the account limits again (SVSB § Runway, `[status:proposed]`). */
export const ACCOUNT_REFRESH_INTERVAL_MS = 30_000;

/** The runway under which the chip is in the warning color (SVSB § Colors). */
export const WARNING_RUNWAY_MS = 30 * 60 * 1000;

/** The Switch Account button's label, in the current locale. */
export function switchButtonLabel(): string {
  return format(t`Switch Account`);
}

/** Why the button is disabled for a session launched with a named account. */
export function pinnedReason(): string {
  return format(
    t({
      ctx: 'account switch disabled',
      comment: 'the session was launched with a named account',
    })`pinned`,
  );
}

/** A figure the server did not state. */
function unknownWord(): string {
  return format(t({ ctx: 'account figure' })`unknown`);
}

/** A figure still being read from the hub. */
function checkingWord(): string {
  return format(t`checking…`);
}

/** The session's account is not in the hub's account limits. */
function noSuchAccount(): string {
  return format(t`the hub lists no such account`);
}

/** A window (or runway) that reached its limit. */
function limitedWord(): string {
  return format(t({ ctx: 'usage limit state' })`limited`);
}

/** A whole percentage of a usage limit (`42%`); `percent` is already worded as digits. */
function percentFigure(percent: string): string {
  return format(t({ comment: 'percent: a whole percentage of a usage limit (42)' })`${percent}%`);
}
/** The most characters of a served name or plan the popup shows. */
const MAX_SERVED_TEXT_CHARS = 48;

/** A served text with its control characters removed and cut to a bounded length. */
function clean(text: string): string {
  // eslint-disable-next-line no-control-regex
  let result = text.replace(/[\u0000-\u001f\u007f-\u009f]/g, '');
  const chars = [...result];
  if (chars.length > MAX_SERVED_TEXT_CHARS) {
    result = `${chars.slice(0, MAX_SERVED_TEXT_CHARS - 1).join('')}…`;
  }
  return result;
}

/**
 * A duration as the account limits page says it, in its two largest units,
 * truncated (`3d4h`, `1h12m`, `22m`; `<1m` under a minute).
 */
export function shortDuration(ms: number): string {
  if (ms < 60_000) return lessThanAMinuteShort();
  const total = Math.floor(ms / 60_000);
  const dayCount = Math.floor(total / (24 * 60));
  // A string, so a span of 1,000 days or more keeps its English digits ungrouped.
  const days = String(dayCount);
  const hours = Math.floor(total / 60) % 24;
  const minutes = total % 60;
  if (dayCount === 0) {
    if (hours === 0) return minutesShort(minutes);
    return minutes === 0
      ? hoursShort(hours)
      : format(
          t({
            comment:
              'hours, minutes: a span in hours and minutes, abbreviated without a space (1h12m)',
          })`${hours}h${minutes}m`,
        );
  }
  return hours === 0
    ? daysShort(days)
    : format(
        t({
          comment: 'days, hours: a span in days and hours, abbreviated without a space (3d4h)',
        })`${days}d${hours}h`,
      );
}

/** Why a request for account data failed, in a fixed vocabulary: the viewer never shows response text. */
export function sourceErrorReason(status: number): string {
  return status > 0
    ? format(t({ comment: 'status: an HTTP status code (503)' })`the hub answered HTTP ${status}`)
    : format(t`the hub did not answer`);
}

/** The HTTP status of a failed read; `0` when it got no answer. */
function statusOf(error: unknown): number {
  return error instanceof ApiClientError ? error.status : 0;
}

// =============================================================================
// The runway chip (SVSB § Segments, "Runway")
// =============================================================================

/** How the chip is colored: the text color, the warning color under 30 minutes, the error color while limited. */
export type RunwayTone = 'normal' | 'warning' | 'error';

/** The chip's text, `⟳ 1h40m` or `⟳ resets 2h`. */
export interface RunwaySegment {
  text: string;
  tone: RunwayTone;
}

/** The account-wide windows of `account`, in the popup's order: 5-hour, weekly, then the others a provider states. */
function accountWideWindows(account: AccountLimits): AccountLimitWindow[] {
  const found: AccountLimitWindow[] = [];
  for (const kind of ['rolling_5h', 'weekly', 'daily', 'monthly']) {
    const window = account.windows.find(w => w.scope === '' && w.window_kind === kind);
    if (window) found.push(window);
  }
  return found;
}

/** The runway the server served for the account-wide window of `kind`. */
function servedRunway(account: AccountLimits, kind: string): AccountRunway | null {
  const runways = account.runway;
  if (!runways) return null;
  if (kind === 'rolling_5h') return runways.rolling_5h ?? null;
  if (kind === 'weekly') return runways.weekly ?? null;
  return null;
}

/**
 * The chip for `account` at `nowMs`, from what the server served (SVSB-AREQ7),
 * the TUI's `runway_segment`:
 *
 * - `⟳ <duration>`: the time until the binding window reaches the rotation point
 *   (the served `at_ms` of the runway named `binding`);
 * - `⟳ resets <duration>`: no window exhausts before it resets (or the server
 *   serves no runway): the account's nearest reset ahead of its account-wide
 *   5-hour and weekly windows;
 * - while a window is limited, `⟳ resets <duration>` in the error color, until
 *   the last limited window resets.
 *
 * `null` when the account has no such window with a reset ahead: no chip.
 */
export function runwaySegment(account: AccountLimits, nowMs: number): RunwaySegment | null {
  const windows = accountWideWindows(account).filter(
    w => w.window_kind === 'rolling_5h' || w.window_kind === 'weekly',
  );
  if (windows.length === 0) return null;
  // A limited window: the account is usable again when the last limited one resets.
  const limitedAt = windows
    .filter(
      w => w.status === 'limited' || servedRunway(account, w.window_kind)?.state === 'limited',
    )
    .map(w => {
      const runway = servedRunway(account, w.window_kind);
      const held = runway?.state === 'limited' ? (runway.at_ms ?? null) : null;
      return held ?? w.reset_at_ms;
    })
    .filter((at): at is number => at !== null && at > nowMs);
  if (limitedAt.length > 0) {
    return { text: runwayResetsText(shortDuration(Math.max(...limitedAt) - nowMs)), tone: 'error' };
  }
  const bindingKind = account.runway?.binding ?? null;
  const binding = bindingKind === null ? null : servedRunway(account, bindingKind);
  const exhaustsAt =
    binding?.state === 'exhausts_at' && binding.at_ms != null && binding.at_ms > nowMs
      ? binding.at_ms
      : null;
  if (exhaustsAt !== null) {
    const left = exhaustsAt - nowMs;
    const duration = shortDuration(left);
    return {
      text: format(
        t({
          comment:
            'The runway chip. duration: the time until the account reaches its limit (1h40m)',
        })`⟳ ${duration}`,
      ),
      tone: left < WARNING_RUNWAY_MS ? 'warning' : 'normal',
    };
  }
  const resets = windows
    .map(w => w.reset_at_ms)
    .filter((at): at is number => at !== null && at > nowMs);
  if (resets.length === 0) return null;
  return { text: runwayResetsText(shortDuration(Math.min(...resets) - nowMs)), tone: 'normal' };
}

/** The runway chip while it counts to a reset: `⟳ resets 2h`. */
function runwayResetsText(duration: string): string {
  return format(
    t({
      comment: 'The runway chip. duration: the time until the usage window resets (2h)',
    })`⟳ resets ${duration}`,
  );
}

// =============================================================================
// The account popup's rows (SVSB § Account popup)
// =============================================================================

/** One row of the popup, the TUI's `VersionRow`. */
export type AccountPopupRow =
  | { kind: 'heading'; text: string }
  | { kind: 'figure'; label: string; value: string }
  | { kind: 'note'; text: string };

/** What the viewer holds of the alternates. */
export type AlternatesState =
  | { kind: 'not-asked' }
  | { kind: 'loading' }
  | { kind: 'ready'; items: AccountPickerItems }
  | { kind: 'failed'; status: number };

/** What the viewer holds of the operator's switch. */
export type SwitchState =
  | { kind: 'idle' }
  | { kind: 'sending' }
  | { kind: 'switched'; previous: string; account: string }
  | { kind: 'failed'; words: string };

/** What the viewer holds of the server's answers, frozen for a render. */
export interface AccountSnapshot {
  /** The last account limits served; `null` before the first. */
  list: AccountLimitsList | null;
  /** The status of the last failed read of them (`0`: no answer); `null` when the last read succeeded. */
  listErrorStatus: number | null;
  alternates: AlternatesState;
  switch: SwitchState;
}

/** The account `name` names in `list`: the one whose id (`<agent>:<name>`) or registry name it is. */
export function findAccount(list: AccountLimitsList, name: string): AccountLimits | undefined {
  return (
    list.accounts.find(account => account.account_id === name) ??
    list.accounts.find(account => account.name === name)
  );
}

function windowTitle(kind: string): string {
  switch (kind) {
    case 'rolling_5h':
      return format(t`5-hour window`);
    case 'weekly':
      return format(t`Weekly window`);
    case 'daily':
      return format(t`Daily window`);
    case 'monthly':
      return format(t`Monthly window`);
    default:
      return format(t({ ctx: 'usage-limit window' })`Window`);
  }
}

/** A runway as a figure's value: the time left, or the word for its state. */
function runwayValue(runway: AccountRunway, nowMs: number): string {
  switch (runway.state) {
    case 'exhausts_at':
      return runway.at_ms != null && runway.at_ms > nowMs
        ? shortDuration(runway.at_ms - nowMs)
        : unknownWord();
    case 'not_before_reset':
      return format(t`not before the reset`);
    case 'limited':
      return limitedWord();
    case 'idle':
      return format(t({ ctx: 'usage runway state' })`idle`);
    default:
      return unknownWord();
  }
}

/** The rows of one window: utilization, reset and, for the windows the server serves a runway for, burn rate and runway. */
function windowRows(
  account: AccountLimits,
  window: AccountLimitWindow,
  nowMs: number,
): AccountPopupRow[] {
  const rows: AccountPopupRow[] = [
    { kind: 'heading', text: windowTitle(window.window_kind) },
    {
      kind: 'figure',
      label: format(t({ ctx: 'usage-limit utilization' })`Used`),
      value:
        window.used_percent === null
          ? unknownWord()
          : percentFigure(window.used_percent.toFixed(0)),
    },
    {
      kind: 'figure',
      label: format(t`Resets in`),
      value:
        window.reset_at_ms !== null && window.reset_at_ms > nowMs
          ? shortDuration(window.reset_at_ms - nowMs)
          : unknownWord(),
    },
  ];
  const runway = servedRunway(account, window.window_kind);
  if (runway) {
    let rate: string | null = null;
    if (runway.rate_pct_per_hour != null) {
      const percent = runway.rate_pct_per_hour.toFixed(1);
      rate = format(
        t({
          comment: 'percent: percentage points of a usage limit used per hour (4.2)',
        })`${percent}%/h`,
      );
    }
    rows.push({
      kind: 'figure',
      label: format(t`Burn rate`),
      value: rate ?? unknownWord(),
    });
    rows.push({
      kind: 'figure',
      label: format(t({ ctx: 'time until a usage limit is reached' })`Runway`),
      value: runwayValue(runway, nowMs),
    });
  }
  return rows;
}

/** The alternates group: the accounts the server offers to move the session to, in the order it serves them. */
function alternatesRows(current: string, state: AlternatesState, nowMs: number): AccountPopupRow[] {
  const alternatesLabel = format(t({ ctx: 'other accounts to switch to' })`Alternates`);
  const rows: AccountPopupRow[] = [{ kind: 'heading', text: alternatesLabel }];
  switch (state.kind) {
    case 'not-asked':
    case 'loading':
      rows.push({ kind: 'figure', label: alternatesLabel, value: checkingWord() });
      break;
    case 'failed':
      rows.push({ kind: 'note', text: sourceErrorReason(state.status) });
      break;
    case 'ready': {
      if (state.items.pinned) {
        rows.push({
          kind: 'note',
          text: format(t`launched with a named account: the proxy picks no alternate`),
        });
        break;
      }
      const choosable = state.items.accounts.filter(
        account => !account.current && account.disabled === null && account.account !== current,
      );
      if (choosable.length === 0) {
        rows.push({ kind: 'note', text: format(t`no other account is available`) });
      }
      for (const account of choosable) {
        const label = account.plan
          ? `${clean(account.account)} · ${clean(account.plan)}`
          : clean(account.account);
        let value = noReadingLabel();
        if (account.headroom) {
          const left = Math.round(
            Math.min(1, Math.max(0, account.headroom.remainingFraction)) * 100,
          );
          const window = clean(account.headroom.window);
          if (account.resetsAtMs !== null && account.resetsAtMs > nowMs) {
            const span = formatSpanMs(account.resetsAtMs - nowMs);
            value = format(
              t({
                comment:
                  'left: the share of the usage limit still available, 0 to 100; window: the usage window as the server names it (5h); span: when it resets (12m)',
              })`${left}% left (${window}) · resets in ${span}`,
            );
          } else {
            value = format(
              t({
                comment:
                  'left: the share of the usage limit still available, 0 to 100; window: the usage window as the server names it (5h)',
              })`${left}% left (${window})`,
            );
          }
        }
        rows.push({ kind: 'figure', label, value });
      }
      break;
    }
  }
  return rows;
}

/**
 * The account popup's rows (§ Account popup), in order: the active account and
 * its plan, each window with its utilization, reset, burn rate and runway, then
 * the alternates. `account` is the session's account as its latest usage record
 * names it, `nowMs` the viewer's clock.
 */
export function accountPopupRows(
  account: string | null,
  snapshot: AccountSnapshot,
  nowMs: number,
): AccountPopupRow[] {
  if (account === null) {
    return [
      { kind: 'note', text: format(t`no request of this session has named its account yet`) },
    ];
  }
  const name = clean(account);
  if (snapshot.list === null) {
    const rows: AccountPopupRow[] = [{ kind: 'heading', text: name }];
    rows.push(
      snapshot.listErrorStatus !== null
        ? { kind: 'note', text: sourceErrorReason(snapshot.listErrorStatus) }
        : { kind: 'figure', label: accountLabel(), value: checkingWord() },
    );
    return rows;
  }
  const active = findAccount(snapshot.list, name);
  if (!active) {
    return [
      { kind: 'heading', text: name },
      { kind: 'note', text: noSuchAccount() },
    ];
  }
  const rows: AccountPopupRow[] = [{ kind: 'heading', text: clean(active.name) }];
  // The plan as the picker words it for the account (`Claude Max 20x`) once it answered,
  // else the provider's tier as the limits state it.
  const worded =
    snapshot.alternates.kind === 'ready'
      ? snapshot.alternates.items.accounts.find(candidate => candidate.account === active.name)
          ?.plan
      : undefined;
  const plan = worded ?? active.plan_tier;
  rows.push({
    kind: 'figure',
    label: format(t({ ctx: 'subscription plan' })`Plan`),
    value: plan ? clean(plan) : unknownWord(),
  });
  if (snapshot.listErrorStatus !== null) {
    const reason = sourceErrorReason(snapshot.listErrorStatus);
    rows.push({
      kind: 'note',
      text: format(
        t({
          comment: 'reason: why the account limits could not be read (the hub did not answer)',
        })`${reason}; showing the last answer`,
      ),
    });
  }
  for (const window of accountWideWindows(active)) {
    rows.push(...windowRows(active, window, nowMs));
  }
  rows.push(...alternatesRows(name, snapshot.alternates, nowMs));
  return rows;
}

/** The `Account` figure's label. */
function accountLabel(): string {
  return format(t({ ctx: 'subscription account' })`Account`);
}

// =============================================================================
// The cost popup's account rows (SVSB § Cost popup, SVSB-AREQ17; WPAR-AREQ1)
// =============================================================================

/** The cost popup's `Limits` row. */
export interface CostPopupLimits {
  /** Each window's part (`5h 42%, resets 1h40m`, `5h limited, resets 1h10m`), or the one word
   * `checking…` / `unknown`; the row joins them with ` · ` and wraps between them. */
  parts: string[];
  /** A window is limited: the value is drawn in the error color. */
  limited: boolean;
}

/** The cost popup's two account rows, the TUI's `CostPopupAccount`. */
export interface CostPopupAccount {
  /** The `Account` row's value: the account, then its plan when the server lists one. */
  account: string;
  /** The `Limits` row; `null` when the account has neither a 5-hour nor a weekly window. */
  limits: CostPopupLimits | null;
}

/** A window's short name in the `Limits` row. */
function shortWindowName(kind: string): string {
  return kind === 'rolling_5h'
    ? format(t({ comment: 'the 5-hour usage window, abbreviated' })`5h`)
    : format(t({ ctx: 'usage window', comment: 'the weekly usage window, abbreviated' })`week`);
}

/**
 * The cost popup's account rows for the session's `account` (its latest usage record's), from
 * what the server served, at `nowMs`. `null` before a request names the account. The limits
 * are the account-wide 5-hour and weekly windows (the daily and monthly ones are left to the
 * account popup); `checking…` before the first answer, `unknown` with none, the last answer
 * kept after a failure, as the runway does.
 */
export function costPopupAccount(
  account: string | null,
  snapshot: Pick<AccountSnapshot, 'list' | 'listErrorStatus'>,
  nowMs: number,
): CostPopupAccount | null {
  if (account === null) return null;
  const name = clean(account);
  const word = (text: string): CostPopupLimits => ({ parts: [text], limited: false });
  if (snapshot.list === null) {
    return {
      account: name,
      limits: word(snapshot.listErrorStatus !== null ? unknownWord() : checkingWord()),
    };
  }
  const active = findAccount(snapshot.list, name);
  if (!active) return { account: name, limits: word(unknownWord()) };
  const windows = accountWideWindows(active).filter(
    window => window.window_kind === 'rolling_5h' || window.window_kind === 'weekly',
  );
  const parts = windows.map(window => {
    const used =
      window.status === 'limited'
        ? limitedWord()
        : window.used_percent === null
          ? unknownWord()
          : percentFigure(window.used_percent.toFixed(0));
    const name = shortWindowName(window.window_kind);
    if (window.reset_at_ms !== null && window.reset_at_ms > nowMs) {
      const duration = shortDuration(window.reset_at_ms - nowMs);
      return format(
        t({
          comment:
            'name: a usage window, abbreviated (5h, week); used: its utilization (42%, limited, unknown); duration: when it resets (1h40m)',
        })`${name} ${used}, resets ${duration}`,
      );
    }
    return format(
      t({
        comment:
          'name: a usage window, abbreviated (5h, week); used: its utilization (42%, limited, unknown)',
      })`${name} ${used}`,
    );
  });
  return {
    account: active.plan_tier
      ? `${clean(active.name)} · ${clean(active.plan_tier)}`
      : clean(active.name),
    limits:
      parts.length === 0
        ? null
        : { parts, limited: windows.some(window => window.status === 'limited') },
  };
}

// =============================================================================
// Switch Account (SVSB § Account popup: the button, the confirmation, the notes)
// =============================================================================

/** The Switch Account button (§ Account popup). */
export type SwitchButton = { state: 'enabled' } | { state: 'disabled'; reason: string };

/**
 * The cost line of the confirmation: one of the four forms of § Account popup,
 * "The confirmation" (`about ~$0.0792 if the cache is warm`, `counting…`,
 * `cost not known`, `the cache has expired: no extra cost`), after the stem
 * `The next request rewrites the cached prefix: ` (the next request reads no
 * cache the old account wrote). Each form is one whole message.
 */
export function switchCostText(cost: ColdCost): string {
  switch (cost.kind) {
    case 'counting':
      return format(t`The next request rewrites the cached prefix: counting…`);
    case 'unknown':
      return format(t`The next request rewrites the cached prefix: cost not known`);
    case 'expired':
      return format(
        t`The next request rewrites the cached prefix: the cache has expired: no extra cost`,
      );
    case 'warm': {
      const amount = formatColdCost(cost.microUsd);
      return format(
        t({
          comment: 'amount: the estimated extra cost in US dollars ($0.0792)',
        })`The next request rewrites the cached prefix: about ~${amount} if the cache is warm`,
      );
    }
  }
}

/**
 * The confirmation's target line for `choice`: `Switch to <account>`, or
 * `Switch to the account <strategy title> picks` for an Auto entry (the title is
 * the one the server served, because the proxy host chooses when it receives the
 * request and the confirmation says so rather than naming an account it cannot
 * promise).
 */
export function switchTargetText(choice: AccountPickerChoice, items: AccountPickerItems): string {
  if (choice.kind === 'account') {
    const account = choice.account;
    return format(t({ comment: 'account: the name of an account' })`Switch to ${account}`);
  }
  const title =
    items.strategies.find(served => served.name === choice.strategy)?.title ?? choice.strategy;
  return format(
    t({
      comment:
        'title: an account-selection strategy (Balanced); it picks the account when the request is sent',
    })`Switch to the account ${title} picks`,
  );
}

/**
 * The request choosing `choice` sends: `target_account` for an account,
 * `strategy` (the strategy's name, `balanced` for the default) for an Auto
 * entry; never both.
 */
export function switchRequestFor(choice: AccountPickerChoice): AccountSwitchRequest {
  return choice.kind === 'account'
    ? { target_account: choice.account }
    : { strategy: choice.strategy };
}

/**
 * A refused or failed switch in words (§ Account popup, "As implemented"): the
 * viewer's own words for each reason, never response text.
 */
export function switchFailureWords(failure: AccountSwitchFailure): string {
  if (failure.reason === 'pinned') return format(t`the session was launched with a named account`);
  if (failure.reason === 'no_alternate') {
    return format(t`no other account is permitted and not limited`);
  }
  if (failure.reason === 'target_not_permitted') return format(t`that account cannot be used now`);
  switch (failure.status) {
    case 400:
      return failure.code === 'unknown_strategy'
        ? format(t`the proxy host does not serve that strategy`)
        : format(t`the hub refused the request`);
    case 429:
      return format(t`another switch is in progress, try again`);
    case 503:
      return format(t`no proxy is serving this session`);
    case 504:
      return format(t`the proxy did not answer in time`);
    case 502:
      return format(t`the proxy answered with an error`);
    default:
      // 0 (no answer) and any other status: the words every failed read uses.
      return sourceErrorReason(failure.status);
  }
}

/** The notes under the button that say what became of the operator's switch. */
export function switchNotes(state: SwitchState): string[] {
  switch (state.kind) {
    case 'idle':
      return [];
    case 'sending':
      return [format(t`switching…`)];
    case 'switched': {
      const account = clean(state.account);
      return [
        format(
          t({
            comment: 'account: the account the session now uses',
          })`Switched to ${account}: the next request uses it`,
        ),
      ];
    }
    case 'failed': {
      const words = state.words;
      return [
        format(
          t({
            comment: 'words: why the switch failed (the proxy did not answer in time)',
          })`Not switched: ${words}`,
        ),
        format(t`The session stays on its account`),
      ];
    }
  }
}

// =============================================================================
// The ViewModel
// =============================================================================

/** The reads and writes of the account popup; the page's services supply the live ones. */
export interface AccountPopupServices {
  /** `GET /api/v1/account-limits`. */
  listAccountLimits(): Promise<AccountLimitsList>;
  /** `GET /api/v1/account-picker?agent=..&sessionId=..`. */
  getAccountPicker(query: AccountPickerQuery): Promise<AccountPickerItems>;
  /** `POST /api/v1/sessions/{id}/account-switch`. */
  postAccountSwitch(
    sessionId: string,
    request: AccountSwitchRequest,
  ): Promise<AccountSwitchResponse>;
  /** The viewer's clock in Unix milliseconds. */
  now(): number;
}

/** What the popup needs of the page's context breakdown: the cost of the switch, and asking for it. */
export interface AccountPopupBreakdown {
  /** `ContextBreakdownVM.coldCost`. */
  coldCost(): ColdCost;
  /** The context breakdown is asked for (`ContextBreakdownVM.open`): it asks nothing it already holds. */
  ask(): void;
}

/** The part of a session event the VM reads (`llm_usage` records). */
export interface AccountUsageEvent {
  type?: string;
  account?: string;
  completedAtMs?: number;
  timestamp?: number;
}

/** See the module comment. */
export class AccountPopupVM {
  private sessionId: string | null = null;
  private account: string | null = null;
  /** The completion time (and, on a tie, the arrival) that made `account` the latest. */
  private accountKey = Number.NEGATIVE_INFINITY;
  private list: AccountLimitsList | null = null;
  private listErrorStatus: number | null = null;
  private listInFlight = false;
  private openingInFlight = false;
  private alternates: AlternatesState = { kind: 'not-asked' };
  private switchState: SwitchState = { kind: 'idle' };
  private picker: AccountPickerVM | null = null;
  /** The items the open picker was last given, so one answer is set once. */
  private syncedItems: AccountPickerItems | null = null;
  private asked = 0;
  /** Bumps when the session changes, so a late answer for an earlier session is dropped. */
  private generation = 0;
  private readonly listeners = new Set<() => void>();

  constructor(
    private readonly services: AccountPopupServices,
    private readonly breakdown: AccountPopupBreakdown,
  ) {}

  /** How many reads went out (limits and alternates), for the tests of "asks nothing". */
  get asks(): number {
    return this.asked;
  }

  /** Calls `listener` after every change; returns the unsubscribe. */
  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  /** The session the chip describes. Another session forgets everything held for the earlier one. */
  setSession(sessionId: string | null): void {
    if (sessionId === this.sessionId) return;
    this.generation += 1;
    this.sessionId = sessionId;
    this.account = null;
    this.accountKey = Number.NEGATIVE_INFINITY;
    this.list = null;
    this.listErrorStatus = null;
    this.listInFlight = false;
    this.openingInFlight = false;
    this.alternates = { kind: 'not-asked' };
    this.switchState = { kind: 'idle' };
    this.picker = null;
    this.notify();
  }

  /**
   * One event of the session's event stream. An `llm_usage` record that names its
   * account makes that account the session's when it completed no earlier than
   * the one held; the limits are read when the account becomes known or changes.
   */
  observe(event: AccountUsageEvent): void {
    if (event.type !== 'llm_usage' || !event.account) return;
    const key = event.completedAtMs ?? event.timestamp ?? 0;
    if (key < this.accountKey) return;
    this.accountKey = key;
    if (event.account === this.account) return;
    this.account = event.account;
    this.notify();
    this.refresh();
  }

  /** The session's account as its latest usage record names it. */
  get currentAccount(): string | null {
    return this.account;
  }

  /**
   * Reads the account limits (not while a read is awaited). Nothing is asked
   * before a request names the session's account.
   */
  refresh(): void {
    if (this.sessionId === null || this.account === null) return;
    if (this.listInFlight || this.openingInFlight) return;
    this.listInFlight = true;
    const generation = this.generation;
    void this.readLimits().then(() => {
      if (generation !== this.generation) return;
      this.listInFlight = false;
      this.notify();
    });
  }

  /** Reads the limits and keeps the answer; keeps the last good answer when the read fails. */
  private async readLimits(): Promise<void> {
    const generation = this.generation;
    this.asked += 1;
    try {
      const list = await this.services.listAccountLimits();
      if (generation !== this.generation) return;
      this.list = list;
      this.listErrorStatus = null;
    } catch (error) {
      if (generation !== this.generation) return;
      this.listErrorStatus = statusOf(error);
    }
  }

  /** Reads the alternates of `agent` for the session. */
  private async readAlternates(agent: string): Promise<void> {
    const sessionId = this.sessionId;
    const generation = this.generation;
    if (sessionId === null) return;
    this.alternates = { kind: 'loading' };
    this.asked += 1;
    this.notify();
    try {
      const items = await this.services.getAccountPicker({ agent, sessionId });
      if (generation !== this.generation) return;
      this.alternates = { kind: 'ready', items };
    } catch (error) {
      if (generation !== this.generation) return;
      this.alternates = { kind: 'failed', status: statusOf(error) };
    }
  }

  /**
   * The popup opened: asks the limits again and then the alternates of the
   * account's agent, on one chain; asks nothing while an opening's answers are
   * still awaited. The last switch's answer belongs to the popup that asked it.
   */
  open(): void {
    if (this.sessionId === null || this.openingInFlight) return;
    this.openingInFlight = true;
    this.alternates = { kind: 'loading' };
    if (this.switchState.kind !== 'sending') this.switchState = { kind: 'idle' };
    this.notify();
    const generation = this.generation;
    void (async () => {
      await this.readLimits();
      if (generation !== this.generation) return;
      this.notify();
      const agent = this.sessionAgent();
      if (agent !== null) {
        await this.readAlternates(agent);
      } else {
        // Without the account's agent nothing can be asked: the popup says the hub lists no such account.
        this.alternates = { kind: 'not-asked' };
      }
      if (generation !== this.generation) return;
      this.openingInFlight = false;
      this.notify();
    })();
  }

  /** The agent of the session's account, as the account limits name it: the agent whose accounts the picker lists. */
  sessionAgent(): string | null {
    if (this.list === null || this.account === null) return null;
    return findAccount(this.list, clean(this.account))?.agent ?? null;
  }

  // -- What the view draws --------------------------------------------------

  private snapshot(): AccountSnapshot {
    return {
      list: this.list,
      listErrorStatus: this.listErrorStatus,
      alternates: this.alternates,
      switch: this.switchState,
    };
  }

  /**
   * The chip: `null` hides it (no account named yet, no answer yet, the account
   * not in the served limits, or no window with a reset ahead).
   */
  segment(): RunwaySegment | null {
    if (this.list === null || this.account === null) return null;
    const active = findAccount(this.list, clean(this.account));
    return active ? runwaySegment(active, this.services.now()) : null;
  }

  /** The popup's rows. */
  rows(): AccountPopupRow[] {
    return accountPopupRows(this.account, this.snapshot(), this.services.now());
  }

  /** The cost popup's account rows (SVSB-AREQ17); `null` before a request names the account. */
  costRows(): CostPopupAccount | null {
    return costPopupAccount(this.account, this.snapshot(), this.services.now());
  }

  /**
   * The Switch Account button: offered once the hub has listed the session's
   * account (the picker needs its agent), disabled with {@link pinnedReason}
   * for a session launched with a named account (`pinned` of the picker's
   * answer).
   */
  switchButton(): SwitchButton | null {
    if (this.sessionAgent() === null) return null;
    return this.alternates.kind === 'ready' && this.alternates.items.pinned
      ? { state: 'disabled', reason: pinnedReason() }
      : { state: 'enabled' };
  }

  /** The notes under the button. */
  notes(): string[] {
    return switchNotes(this.switchState);
  }

  /** The open Switch Account picker; `null` when none is open. */
  get switchPicker(): AccountPickerVM | null {
    return this.picker;
  }

  // -- Switch Account -------------------------------------------------------

  /**
   * The Switch Account button was pressed: opens the picker with the confirm
   * step over the items the hub served for the popup, and asks for the context
   * breakdown whose cost the confirmation states. Nothing is sent before Confirm.
   * `null` (nothing opens) while the button is disabled or not offered.
   */
  beginSwitch(): AccountPickerVM | null {
    const agent = this.sessionAgent();
    if (agent === null || this.picker) return this.picker;
    if (this.alternates.kind === 'ready' && this.alternates.items.pinned) return null;
    this.breakdown.ask();
    const picker = new AccountPickerVM({
      agent,
      now: () => this.services.now(),
      confirmLines: row => [
        this.alternates.kind === 'ready' ? switchTargetText(row.choice, this.alternates.items) : '',
        switchCostText(this.breakdown.coldCost()),
      ],
      onChoose: choice => {
        this.closeSwitch();
        void this.send(switchRequestFor(choice));
      },
      onClose: () => this.closeSwitch(),
    });
    this.picker = picker;
    this.syncedItems = null;
    this.syncPicker();
    this.notify();
    return picker;
  }

  /** Closes the picker without sending anything. */
  closeSwitch(): void {
    if (!this.picker) return;
    this.picker = null;
    this.notify();
  }

  /** The cost the confirmation states changed (the breakdown arrived): redraws the confirmation. */
  costChanged(): void {
    this.picker?.refresh();
  }

  /** Brings the open picker up to date with what the hub served of the alternates. */
  private syncPicker(): void {
    const picker = this.picker;
    if (!picker) return;
    switch (this.alternates.kind) {
      case 'ready':
        // The items once per answer: a redraw for another reason leaves the picker as it is.
        if (this.syncedItems !== this.alternates.items || picker.status !== 'ready') {
          this.syncedItems = this.alternates.items;
          picker.setItems(this.alternates.items);
        }
        break;
      case 'failed':
        picker.setError(sourceErrorReason(this.alternates.status));
        break;
      case 'not-asked':
        picker.setError(noSuchAccount());
        break;
      case 'loading':
        if (picker.status !== 'ready') picker.setLoading();
        break;
    }
  }

  /**
   * The operator confirmed a switch: sends `request` and keeps the answer for the
   * popup. Nothing is sent while another switch awaits its answer. After a switch
   * the hub performed, the limits and the alternates are read again, so the popup
   * follows it (the chip follows with the session's next request). A refusal
   * leaves the session on its account, and the popup says why.
   */
  async send(request: AccountSwitchRequest): Promise<void> {
    const sessionId = this.sessionId;
    if (sessionId === null || this.switchState.kind === 'sending') return;
    const generation = this.generation;
    this.switchState = { kind: 'sending' };
    this.notify();
    try {
      const answer = await this.services.postAccountSwitch(sessionId, request);
      if (generation !== this.generation) return;
      this.switchState = {
        kind: 'switched',
        previous: answer.previous_account,
        account: answer.account,
      };
    } catch (error) {
      if (generation !== this.generation) return;
      this.switchState = {
        kind: 'failed',
        words: switchFailureWords(readAccountSwitchFailure(error)),
      };
      this.notify();
      return;
    }
    this.notify();
    await this.readLimits();
    if (generation !== this.generation) return;
    this.notify();
    const agent = this.sessionAgent();
    if (agent !== null) {
      await this.readAlternates(agent);
      if (generation !== this.generation) return;
      this.notify();
    }
  }

  private notify(): void {
    this.syncPicker();
    for (const listener of [...this.listeners]) listener();
  }
}
