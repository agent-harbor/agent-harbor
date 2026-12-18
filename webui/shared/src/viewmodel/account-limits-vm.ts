/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Account Limits Dashboard ViewModel (`specs/Account-Limits-Dashboard.md`
 * § WebUI dashboard; milestones AL5 and AL11b).
 *
 * Pure, framework-free functions that turn the `GET /api/v1/account-limits`
 * list and its SSE events (`snapshot`, `window_updated`,
 * `credentials_updated`) into view-ready state for the `/portal/account-limits`
 * page: per-provider grouping, the "sort by soonest availability" order,
 * filters, meters with live reset countdowns, credential expiry rows,
 * provenance and collector notes, and (AL11b) each account's manual refresh:
 * its Refresh button and the outcome in plain words.
 *
 * **Where the data comes from (AL41).** From AL40 the daemon's answers are
 * the hub's fleet view, relayed, or its local copy when the hub cannot be
 * read, and every answer carries `view` (spec § "The `view` object").
 * {@link toViewLine} words it for the page's header: a quiet line for the
 * hub's view and for a device without a hub, a warning banner for a local
 * copy, which never reads like the hub's view (spec § "The local fallback
 * copy"). {@link applyView} follows the stream's `view` event,
 * {@link applyDeviceStatus} another device's refreshes
 * (`device_status_updated`), and {@link applyRefreshPushed} the hub's
 * acknowledgement of a manual refresh (`refresh_pushed`).
 *
 * **Clock.** The server computes freshness and availability at the list's
 * `now_ms`. The page ticks every second, so every function here takes the
 * time to render at explicitly. {@link serverNowMs} re-bases the local clock
 * on the server's: each list or event records the offset between the
 * server's `now_ms` and the local time it arrived, so a countdown is
 * `reset_at_ms - (localNow + offset)` and is corrected on every SSE update.
 * Between updates the view applies the two transitions time alone causes
 * (spec § Staleness and presumed resets): a window whose reset passed rolls
 * over (presumed 0 %, status unknown), and an account held until a time that
 * has passed is available. The presumed 0 % decides the availability, the
 * pacing and the orders only; it is never shown (AL51, Open Question 23
 * Option B): a rolled-over window's cell is its reset time,
 * {@link rolledOverCellLabel}. Staleness itself is left to the server: its
 * budget depends on scheduler state the client does not see.
 *
 * **Never a secret.** As in `credentials-vm.ts`, the render model is a
 * whitelist projection: only the fields named here are copied from the wire
 * objects, so an unexpected `token`, `cookie` or `seed` field on a response
 * can never reach the DOM (AL-AREQ6).
 *
 * **Key principle** (as for every WebUI ViewModel): semantic state is exposed
 * as enums, not colors or CSS classes. The View maps tones to the design
 * system's tokens.
 */

import type {
  AccountAvailability,
  AccountCredentialFacts,
  AccountCredentialSummary,
  AccountCredentialsUpdated,
  AccountFiveHourLimit,
  AccountLatestBinding,
  AccountLimitCollector,
  AccountLimitWindow,
  AccountLimitWindowUpdated,
  AccountLimits,
  AccountLimitsList,
  AccountLimitsRefreshAccepted,
  AccountLastRefresh,
  AccountLimitsRefreshFinished,
  AccountLimitsRefreshRecorded,
  AccountLimitsRefreshRefused,
  AccountLimitsRefreshPushed,
  AccountLimitsRefreshStarted,
  AccountLimitsDeviceStatusUpdated,
  AccountLimitsSyncStatus,
  AccountLimitsView,
  AccountPlan,
  AccountSubscriptionView,
  CredentialLimitsSummary,
} from '@agent-harbor/rest-client';

import { format, t, tn } from '../l10n';

import { expirySeverity, factorKindLabel, formatExpiry } from './credentials-vm.js';
import type { UrgencySeverity } from './credentials-vm.js';
import { formatCountdown } from './session-account-affinity-vm.js';

// =============================================================================
// Constants
// =============================================================================

const SECOND_MS = 1_000;
const MINUTE_MS = 60 * SECOND_MS;
const HOUR_MS = 60 * MINUTE_MS;
const DAY_MS = 24 * HOUR_MS;

/**
 * How often the page re-reads the list when the SSE stream is unavailable
 * (spec § WebUI dashboard, "Polling every 60 s is the fallback").
 */
export const POLL_FALLBACK_INTERVAL_MS = 60 * SECOND_MS;

/** How often the countdowns tick. */
export const COUNTDOWN_TICK_MS = SECOND_MS;

// =============================================================================
// Dashboard state: the list as received, plus the server clock offset
// =============================================================================

/**
 * The dashboard's data: the accounts as the server last described them, and
 * the offset between the server's clock and this browser's.
 */
export interface AccountLimitsState {
  accounts: AccountLimits[];
  /** `server now_ms - local Date.now()` when the newest list or event arrived. */
  clockOffsetMs: number;
  /** The device daemon's server synchronization (AL16), when it reports one. */
  syncStatus?: AccountLimitsSyncStatus;
  /**
   * Where the accounts come from (AL40, AL41): the hub's view or a marked
   * local copy. Absent from a daemon older than AL40, whose answer reads as
   * `local` ({@link toViewLine}).
   */
  view?: AccountLimitsView;
  /**
   * The refreshes this page saw start and not yet finish, by account, then by
   * `refresh_id`, with their start (server ms; AL26). Two runs of one account
   * can overlap (an operator's refresh and the daemon's stale turn), so the
   * card's mark goes only when the last of them finishes. A fresh list resets
   * it: the list's `refreshing` is the server's own account of what runs.
   */
  refreshRuns?: Readonly<Record<string, Readonly<Record<string, number>>>>;
}

/** The state of a freshly received list (`GET` or the SSE `snapshot`). */
export function stateFromList(list: AccountLimitsList, receivedAtMs: number): AccountLimitsState {
  return {
    accounts: list.accounts,
    clockOffsetMs: list.now_ms - receivedAtMs,
    ...(list.sync_status ? { syncStatus: list.sync_status } : {}),
    ...(list.view ? { view: list.view } : {}),
  };
}

/** The server's time now, from this browser's clock and the recorded offset. */
export function serverNowMs(state: AccountLimitsState, localNowMs: number): number {
  return localNowMs + state.clockOffsetMs;
}

/** Apply an SSE `sync_status` (AL16): the daemon's synchronization state. */
export function applySyncStatus(
  state: AccountLimitsState,
  status: AccountLimitsSyncStatus,
): AccountLimitsState {
  return { ...state, syncStatus: status };
}

/** The header line saying where the merged state comes from (AL16). */
export interface SyncLineModel {
  /** `ok` (merged from the server), `warning` (unreachable), `muted` (local or connecting). */
  tone: 'ok' | 'warning' | 'muted';
  text: string;
}

/**
 * The dashboard's sync line (spec § WebUI dashboard, "Sync status"): "Merged
 * from server hub, last sync 12s ago", "Server hub unreachable since 13:02 —
 * showing this device's data", or "This device's data only (no sync
 * server)". `null` without a status (a server, an older daemon). The CLI
 * prints the same sentences (`ah credentials status`).
 */
export function toSyncLine(
  status: AccountLimitsSyncStatus | undefined,
  nowMs: number,
  clock: ClockFormat = {},
): SyncLineModel | null {
  if (!status) return null;
  const server = status.server ?? '?';
  switch (status.state) {
    case 'local':
      return { tone: 'muted', text: format(t`This device's data only (no sync server)`) };
    case 'connected': {
      if (status.last_sync_at_ms === undefined) {
        return {
          tone: 'ok',
          text: format(
            t({ comment: 'server: the sync server name' })`Merged from server ${server}`,
          ),
        };
      }
      const age = formatAge(Math.max(0, nowMs - status.last_sync_at_ms));
      return {
        tone: 'ok',
        text: format(
          t({
            comment:
              'server: the sync server name; age: how long ago, e.g. "12s ago" or "just now"',
          })`Merged from server ${server}, last sync ${age}`,
        ),
      };
    }
    case 'unreachable': {
      const since =
        status.unreachable_since_ms === undefined
          ? null
          : formatClockTime(status.unreachable_since_ms, nowMs, clock);
      const why =
        status.reason === 'device_identity_required'
          ? 'refused'
          : status.reason === 'not_configured'
            ? 'not_configured'
            : null;
      return { tone: 'warning', text: serverUnreachableText(server, since, why) };
    }
    default:
      return {
        tone: 'muted',
        text: format(
          t({
            comment: 'server: the sync server name',
          })`Connecting to server ${server} — showing this device's data`,
        ),
      };
  }
}

/** Why a sync server or hub is unreachable, when the daemon names a reason the operator fixes. */
type UnreachableWhy = 'refused' | 'not_configured' | null;

/**
 * The sync line of an unreachable server (AL16), one whole sentence per
 * combination of a known start time and a known reason.
 */
function serverUnreachableText(server: string, since: string | null, why: UnreachableWhy): string {
  if (since === null) {
    switch (why) {
      case 'refused':
        return format(
          t({
            comment: 'server: the sync server name',
          })`Server ${server} unreachable (it refused this device's credential) — showing this device's data`,
        );
      case 'not_configured':
        return format(
          t({
            comment: 'server: the sync server name; [servers] is a configuration section name',
          })`Server ${server} unreachable (not in the [servers] catalog) — showing this device's data`,
        );
      default:
        return format(
          t({
            comment: 'server: the sync server name',
          })`Server ${server} unreachable — showing this device's data`,
        );
    }
  }
  switch (why) {
    case 'refused':
      return format(
        t({
          comment:
            'server: the sync server name; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`Server ${server} unreachable since ${since} (it refused this device's credential) — showing this device's data`,
      );
    case 'not_configured':
      return format(
        t({
          comment:
            'server: the sync server name; since: a local clock time such as "13:02"; [servers] is a configuration section name',
        })`Server ${server} unreachable since ${since} (not in the [servers] catalog) — showing this device's data`,
      );
    default:
      return format(
        t({
          comment:
            'server: the sync server name; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`Server ${server} unreachable since ${since} — showing this device's data`,
      );
  }
}

// =============================================================================
// Where the data comes from: the hub's view or a local copy (AL41; spec
// § WebUI dashboard, "The view line", and § "The local fallback copy")
// =============================================================================

/** How the page receives updates: the stream, polling every 60 s, or neither yet. */
export type AccountLimitsLiveMode = 'connecting' | 'live' | 'polling';

/**
 * Apply an SSE `view` (AL40): the data now comes from another origin (the
 * hub was lost, or is back). The daemon sends a fresh `snapshot` after it,
 * which replaces the accounts; until then the page already says where they
 * will come from. Returns a new state; the input is not modified.
 */
export function applyView(state: AccountLimitsState, view: AccountLimitsView): AccountLimitsState {
  return { ...state, view };
}

/** How the view line reads: `info` for the hub's view and a device without a hub, `warning` for a local copy. */
export type ViewTone = 'info' | 'warning';

/** The header's line saying where the accounts come from (AL41). */
export interface ViewLineModel {
  /** The view's origin; `local` for an answer without one (a daemon older than AL40). */
  origin: string;
  tone: ViewTone;
  /**
   * A warning banner above the table, not the header's quiet line: every
   * origin but `hub` and `local_only`, so a local copy is never mistaken for
   * the hub's view.
   */
  banner: boolean;
  text: string;
}

/** How the page receives updates, as the hub's view line says it (`· live`). */
function liveWords(mode: AccountLimitsLiveMode): string {
  switch (mode) {
    case 'connecting':
      return format(t({ ctx: 'live updates' })`connecting`);
    case 'live':
      return format(t({ ctx: 'live updates' })`live`);
    case 'polling':
      return format(t`updating every 60 s`);
  }
}

/** A hub as the subject of a sentence: "Hub hub-a", or "The hub" when it has no name. */
function hubSubject(hubName: string | null): string {
  return hubName === null
    ? format(t({ ctx: 'sentence subject' })`The hub`)
    : format(
        t({ ctx: 'sentence subject', comment: 'hubName: the hub server name' })`Hub ${hubName}`,
      );
}

/** A hub inside a sentence: "hub hub-a", or "the hub" when it has no name. */
function hubObject(hubName: string | null): string {
  return hubName === null
    ? format(t({ ctx: 'inside a sentence' })`the hub`)
    : format(
        t({ ctx: 'inside a sentence', comment: 'hubName: the hub server name' })`hub ${hubName}`,
      );
}

/**
 * What the hub did, in words, from the view's `reason`: the fixed vocabulary
 * only, never the hub's response text (spec § Failure modes). An unknown
 * reason (a later daemon may add one) reads as "could not be read".
 */
function hubFailurePhrase(hub: string, reason: string | undefined, since: string | null): string {
  if (since !== null) return hubFailureSincePhrase(hub, reason, since);
  switch (reason) {
    case 'unreachable':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} unreachable`,
      );
    case 'timeout':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} not answering`,
      );
    case 'refused':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} refused this device's credential`,
      );
    case 'unavailable':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} unavailable (server error)`,
      );
    case 'unsupported':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} does not serve account limits`,
      );
    // Milestone AL49: a hub named by several addresses (`fallback_urls`).
    case 'all_addresses_unreachable':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} unreachable at every address`,
      );
    case 'all_addresses_timeout':
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} not answering at any address`,
      );
    default:
      return format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} could not be read`,
      );
  }
}

/** {@link hubFailurePhrase} with the time the hub was lost (`since`, a friendly local time). */
function hubFailureSincePhrase(hub: string, reason: string | undefined, since: string): string {
  switch (reason) {
    case 'unreachable':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} unreachable since ${since}`,
      );
    case 'timeout':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} not answering since ${since}`,
      );
    case 'refused':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} refused this device's credential since ${since}`,
      );
    case 'unavailable':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} unavailable (server error) since ${since}`,
      );
    case 'unsupported':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} does not serve account limits since ${since}`,
      );
    case 'all_addresses_unreachable':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} unreachable at every address since ${since}`,
      );
    case 'all_addresses_timeout':
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} not answering at any address since ${since}`,
      );
    default:
      return format(
        t({
          comment:
            'hub: "Hub hub-a" or "The hub", the subject; since: a local clock time such as "13:02" or "Thu 13:02"',
        })`${hub} could not be read since ${since}`,
      );
  }
}

/**
 * Which copy the page shows in the hub's place: the merged fleet copy as of
 * its last merge with the hub, or (`scope: own_device`) this device's own
 * readings only, because the fleet copy is older than
 * `credentials.account-limits.fallback-max-age` or there is none. The view
 * does not carry the bound itself, so the line names the copy's time.
 */
function copyPhrase(view: AccountLimitsView, nowMs: number, clock: ClockFormat): string {
  const asOf =
    typeof view.as_of_ms === 'number' ? formatClockTime(view.as_of_ms, nowMs, clock) : null;
  if (view.scope === 'own_device') {
    return asOf === null
      ? format(t`showing this device's own readings only (this device has no fleet copy)`)
      : format(
          t({
            comment: 'asOf: a local clock time such as "12:58" or "Thu 12:58"',
          })`showing this device's own readings only (the fleet copy, as of ${asOf}, is too old to show)`,
        );
  }
  return asOf === null
    ? format(t`showing this device's local copy`)
    : format(
        t({
          comment: 'asOf: a local clock time such as "12:58" or "Thu 12:58"',
        })`showing this device's local copy as of ${asOf}`,
      );
}

/** {@link copyPhrase} opening a sentence (the `local` origin's line). */
function copyPhraseSentence(view: AccountLimitsView, nowMs: number, clock: ClockFormat): string {
  const asOf =
    typeof view.as_of_ms === 'number' ? formatClockTime(view.as_of_ms, nowMs, clock) : null;
  if (view.scope === 'own_device') {
    return asOf === null
      ? format(t`Showing this device's own readings only (this device has no fleet copy)`)
      : format(
          t({
            comment: 'asOf: a local clock time such as "12:58" or "Thu 12:58"',
          })`Showing this device's own readings only (the fleet copy, as of ${asOf}, is too old to show)`,
        );
  }
  return asOf === null
    ? format(t`Showing this device's local copy`)
    : format(
        t({
          comment: 'asOf: a local clock time such as "12:58" or "Thu 12:58"',
        })`Showing this device's local copy as of ${asOf}`,
      );
}

/** Options of {@link toViewLine}. */
export interface ViewLineOptions {
  clock?: ClockFormat;
  /** How the page receives updates; the hub's line says it (`· live`). */
  live?: AccountLimitsLiveMode;
}

/**
 * The page's view line (spec § WebUI dashboard, "The view line"):
 *
 * - `hub`: "Fleet view from hub hub-a · live" (info);
 * - `local_only`: "This device's data only (no hub configured)" (info);
 * - `local_fallback`: a warning banner naming the hub, what went wrong and
 *   the copy's time, "Hub hub-a unreachable since 13:02; showing this
 *   device's local copy as of 12:58", or "… this device's own readings only
 *   (…)" for `scope: own_device`; a refused credential adds the command that
 *   fixes it;
 * - `local` (the copy was asked for, or a daemon older than AL40 sent no
 *   `view`): a warning banner saying it is this device's copy, not the hub's.
 *
 * No line but the hub's says "Fleet view from hub": the fallback is never
 * presented as the hub's view. Times are friendly local times
 * ({@link formatClockTime}).
 */
export function toViewLine(
  view: AccountLimitsView | undefined,
  nowMs: number,
  options: ViewLineOptions = {},
): ViewLineModel {
  const clock = options.clock ?? {};
  if (view === undefined) {
    return {
      origin: 'local',
      tone: 'warning',
      banner: true,
      text: format(t`Showing this device's local copy; this daemon does not report a hub view`),
    };
  }
  const hubName = typeof view.hub === 'string' && view.hub !== '' ? view.hub : null;
  switch (view.origin) {
    case 'hub': {
      const live = options.live === undefined ? '' : ` · ${liveWords(options.live)}`;
      const fleetView =
        hubName === null
          ? format(t`Fleet view from this hub`)
          : format(t({ comment: 'hubName: the hub server name' })`Fleet view from hub ${hubName}`);
      return {
        origin: 'hub',
        tone: 'info',
        banner: false,
        text: `${fleetView}${live}`,
      };
    }
    case 'local_only':
      return {
        origin: 'local_only',
        tone: 'info',
        banner: false,
        text: format(t`This device's data only (no hub configured)`),
      };
    case 'local_fallback': {
      const since =
        typeof view.hub_unreachable_since_ms === 'number'
          ? formatClockTime(view.hub_unreachable_since_ms, nowMs, clock)
          : null;
      const failure = hubFailurePhrase(hubSubject(hubName), view.reason, since);
      const copy = copyPhrase(view, nowMs, clock);
      // A refused credential is the one failure the operator fixes on this
      // device: name the catalog entry and the command (spec § Failure modes).
      // Both are configuration and a command line, never translated.
      let text: string;
      if (view.reason === 'refused') {
        const entry = `[servers${hubName === null ? '' : `.${hubName}`}]`;
        const command = `ah login${hubName === null ? '' : ` --server ${hubName}`}`;
        text = format(
          t({
            comment:
              'failure: what went wrong with the hub; copy: which copy the page shows instead; entry: a configuration section such as "[servers.hub-a]"; command: a shell command such as "ah login --server hub-a"',
          })`${failure}; ${copy}. Check its ${entry} entry, or run ${command}`,
        );
      } else {
        text = format(
          t({
            comment:
              'failure: what went wrong with the hub, e.g. "Hub hub-a unreachable since 13:02"; copy: which copy the page shows instead, e.g. "showing this device\'s local copy as of 12:58"',
          })`${failure}; ${copy}`,
        );
      }
      return {
        origin: 'local_fallback',
        tone: 'warning',
        banner: true,
        text,
      };
    }
    case 'local': {
      const copy = copyPhraseSentence(view, nowMs, clock);
      return {
        origin: 'local',
        tone: 'warning',
        banner: true,
        text:
          hubName === null
            ? format(
                t({
                  comment:
                    'copy: which copy the page shows, e.g. "Showing this device\'s local copy as of 12:58"',
                })`${copy}, as asked; not the hub's fleet view`,
              )
            : format(
                t({
                  comment:
                    'copy: which copy the page shows, e.g. "Showing this device\'s local copy as of 12:58"; hubName: the hub server name',
                })`${copy}, as asked; not hub ${hubName}'s fleet view`,
              ),
      };
    }
    default:
      // An origin this page does not know (a later daemon): say only what is
      // certain, that it is not the hub's view.
      return {
        origin: view.origin,
        tone: 'warning',
        banner: true,
        text: format(t`Showing data that is not the hub's fleet view`),
      };
  }
}

/**
 * The second header line under the hub's view (spec § WebUI dashboard, "The
 * view line"; § Failure modes): the AL16 `sync_status` stays only when this
 * device's own readings are not reaching the hub, which the hub's view cannot
 * show ("This device's readings have not reached hub hub-a since 13:02"), or
 * when the hub predates AL39 and drops part of what this device pushes.
 * `null` otherwise.
 */
export function toPushLine(
  status: AccountLimitsSyncStatus | undefined,
  nowMs: number,
  clock: ClockFormat = {},
): SyncLineModel | null {
  if (!status) return null;
  const hubName = typeof status.server === 'string' && status.server !== '' ? status.server : null;
  if (status.state === 'unreachable') {
    const since =
      status.unreachable_since_ms === undefined
        ? null
        : formatClockTime(status.unreachable_since_ms, nowMs, clock);
    const why: UnreachableWhy =
      status.reason === 'device_identity_required' || status.reason === 'refused'
        ? 'refused'
        : status.reason === 'not_configured'
          ? 'not_configured'
          : null;
    return { tone: 'warning', text: readingsNotReachedText(hubObject(hubName), since, why) };
  }
  if (status.state === 'connected' && status.reason === 'hub_partial') {
    const hub = hubSubject(hubName);
    return {
      tone: 'warning',
      text: format(
        t({
          comment: 'hub: "Hub hub-a" or "The hub", the subject of the sentence',
        })`${hub} does not store credential expiry or refresh state; update it`,
      ),
    };
  }
  return null;
}

/** The push line of readings that do not reach the hub, one sentence per combination. */
function readingsNotReachedText(hub: string, since: string | null, why: UnreachableWhy): string {
  if (since === null) {
    switch (why) {
      case 'refused':
        return format(
          t({
            comment: 'hub: "hub hub-a" or "the hub"',
          })`This device's readings have not reached ${hub} (it refused this device's credential)`,
        );
      case 'not_configured':
        return format(
          t({
            comment: 'hub: "hub hub-a" or "the hub"; [servers] is a configuration section name',
          })`This device's readings have not reached ${hub} (not in the [servers] catalog)`,
        );
      default:
        return format(
          t({
            comment: 'hub: "hub hub-a" or "the hub"',
          })`This device's readings have not reached ${hub}`,
        );
    }
  }
  switch (why) {
    case 'refused':
      return format(
        t({
          comment: 'hub: "hub hub-a" or "the hub"; since: a local clock time such as "13:02"',
        })`This device's readings have not reached ${hub} since ${since} (it refused this device's credential)`,
      );
    case 'not_configured':
      return format(
        t({
          comment:
            'hub: "hub hub-a" or "the hub"; since: a local clock time such as "13:02"; [servers] is a configuration section name',
        })`This device's readings have not reached ${hub} since ${since} (not in the [servers] catalog)`,
      );
    default:
      return format(
        t({
          comment: 'hub: "hub hub-a" or "the hub"; since: a local clock time such as "13:02"',
        })`This device's readings have not reached ${hub} since ${since}`,
      );
  }
}

/** What applying an SSE update did. */
export interface UpdateResult {
  state: AccountLimitsState;
  /**
   * False when the update names an account the list does not hold (a new
   * registry account, or one that was filtered out): the caller re-reads the
   * list instead, as `ah credentials status --watch` does.
   */
  applied: boolean;
}

function sameWindow(a: AccountLimitWindow, b: AccountLimitWindow): boolean {
  return a.window_kind === b.window_kind && a.scope === b.scope;
}

/**
 * Apply an SSE `window_updated` in place: the account's availability and the
 * one window (added when new), and the clock re-based on the event's `now_ms`.
 * AL48: the event's `five_hour_limit`, when it carries one, replaces the
 * account's, so a flip (a 5-hour reading after an `absent` verdict, or a new
 * verdict) shows at once. An event without one (another provider, or a
 * server that predates AL48) keeps the state the list served: such a server
 * never served one, and a current one sends it on every `anthropic` event.
 * Returns a new state; the input is not modified.
 */
export function applyWindowUpdated(
  state: AccountLimitsState,
  update: AccountLimitWindowUpdated,
  receivedAtMs: number,
): UpdateResult {
  const index = state.accounts.findIndex(account => account.account_id === update.account_id);
  if (index < 0) return { state, applied: false };
  const account = state.accounts[index]!;
  const replaced = account.windows.some(window => sameWindow(window, update.window));
  const windows = replaced
    ? account.windows.map(window => (sameWindow(window, update.window) ? update.window : window))
    : [...account.windows, update.window];
  const accounts = state.accounts.slice();
  accounts[index] = {
    ...account,
    availability: update.availability,
    windows,
    ...(update.five_hour_limit ? { five_hour_limit: update.five_hour_limit } : {}),
  };
  return {
    state: { ...state, accounts, clockOffsetMs: update.now_ms - receivedAtMs },
    applied: true,
  };
}

/** Apply an SSE `credentials_updated` in place, as {@link applyWindowUpdated}. */
export function applyCredentialsUpdated(
  state: AccountLimitsState,
  update: AccountCredentialsUpdated,
  receivedAtMs: number,
): UpdateResult {
  const index = state.accounts.findIndex(account => account.account_id === update.account_id);
  if (index < 0) return { state, applied: false };
  // The summary, the subscription view and the plan (AL48) are replaced with
  // the event's; an event without one (a server that predates AL4b, AL31 or
  // AL48) drops it rather than keeping a stale one.
  const {
    credential_summary: _stale,
    subscription: _staleSubscription,
    plan: _stalePlan,
    ...account
  } = state.accounts[index]!;
  const accounts = state.accounts.slice();
  accounts[index] = {
    ...account,
    signed_in: update.signed_in,
    plan_tier: update.plan_tier,
    availability: update.availability,
    credentials: update.credentials,
    ...(update.credential_summary ? { credential_summary: update.credential_summary } : {}),
    ...(update.subscription ? { subscription: update.subscription } : {}),
    ...(update.plan ? { plan: update.plan } : {}),
  };
  return {
    state: { ...state, accounts, clockOffsetMs: update.now_ms - receivedAtMs },
    applied: true,
  };
}

// =============================================================================
// Live refresh activity (AL26; spec § "The fallback chain of an active
// refresh", "The WebUI refreshes live")
// =============================================================================
//
// The daemon's stale turn is the page's auto-refresh: the page never asks
// for a refresh on its own (a POST is an operator's refresh, outside AL25's
// unattended bounds). It follows every refresh from the stream instead:
// `refresh_started` marks the account as refreshing, `refresh_finished`
// clears the mark, and `refresh_recorded` replaces its last refresh and last
// fallback. Each returns a new state; the input is not modified.

/** Replace one account of `state` by `change(account)`; unknown accounts are not applied. */
function withAccount(
  state: AccountLimitsState,
  accountId: string,
  change: (account: AccountLimits) => AccountLimits,
): UpdateResult {
  const index = state.accounts.findIndex(account => account.account_id === accountId);
  if (index < 0) return { state, applied: false };
  const accounts = state.accounts.slice();
  accounts[index] = change(state.accounts[index]!);
  return { state: { ...state, accounts }, applied: true };
}

/** `state` with account `accountId`'s open refresh runs replaced by `runs`. */
function withRefreshRuns(
  state: AccountLimitsState,
  accountId: string,
  runs: Readonly<Record<string, number>>,
): AccountLimitsState {
  const { [accountId]: _previous, ...others } = state.refreshRuns ?? {};
  const refreshRuns = Object.keys(runs).length > 0 ? { ...others, [accountId]: runs } : others;
  return { ...state, refreshRuns };
}

/**
 * The stream's `refresh_started`, of any refresh (an operator's or the
 * daemon's own): the card shows "Refreshing… (started 4s ago)" at once. A
 * mark that started earlier is kept (the server serves the earliest run).
 * The run is remembered by its `refresh_id` until its `refresh_finished`.
 */
export function applyRefreshActivityStarted(
  state: AccountLimitsState,
  event: AccountLimitsRefreshStarted,
): UpdateResult {
  const result = withAccount(state, event.account_id, account => {
    if (account.refreshing && account.refreshing.started_at_ms <= event.now_ms) return account;
    return {
      ...account,
      refreshing: {
        started_at_ms: event.now_ms,
        ...(event.collector !== undefined ? { collector: event.collector } : {}),
        trigger: event.trigger ?? 'manual',
      },
    };
  });
  if (!result.applied) return result;
  const runs = {
    ...(state.refreshRuns?.[event.account_id] ?? {}),
    [event.refresh_id]: event.now_ms,
  };
  return { state: withRefreshRuns(result.state, event.account_id, runs), applied: true };
}

/**
 * The stream's `refresh_finished`: the run ended, so the card's mark goes,
 * unless another run of the account that this page saw start is still open
 * (an operator's refresh overlapping the daemon's stale turn); the mark then
 * shows the earliest open run's start. The next path of a fallback chain
 * announces itself with its own `refresh_started`. The windows it read
 * arrive as `window_updated`.
 */
export function applyRefreshActivityFinished(
  state: AccountLimitsState,
  event: AccountLimitsRefreshFinished,
): UpdateResult {
  const { [event.refresh_id]: _ended, ...open } = state.refreshRuns?.[event.account_id] ?? {};
  const earliest = Object.values(open).reduce<number | null>(
    (min, started) => (min === null || started < min ? started : min),
    null,
  );
  const result = withAccount(state, event.account_id, account => {
    if (account.refreshing === undefined) return account;
    if (earliest !== null) {
      return { ...account, refreshing: { ...account.refreshing, started_at_ms: earliest } };
    }
    const { refreshing: _done, ...rest } = account;
    return rest;
  });
  if (!result.applied) return result;
  return { state: withRefreshRuns(result.state, event.account_id, open), applied: true };
}

/** The stream's `refresh_recorded`: the account's last refresh and last fallback. */
export function applyRefreshRecorded(
  state: AccountLimitsState,
  event: AccountLimitsRefreshRecorded,
  receivedAtMs: number,
): UpdateResult {
  const result = withAccount(state, event.account_id, account => {
    const { last_fallback: _previous, ...rest } = account;
    return {
      ...rest,
      last_refresh: event.last_refresh,
      ...(event.last_fallback ? { last_fallback: event.last_fallback } : {}),
    };
  });
  return result.applied
    ? {
        state: { ...result.state, clockOffsetMs: event.now_ms - receivedAtMs },
        applied: true,
      }
    : result;
}

/**
 * The stream's `device_status_updated` (AL39, applied from AL41): a device's
 * collector state, in-flight refreshes or refresh records changed on the hub.
 * The event names the accounts only, so the page re-reads them
 * (`GET /account-limits/{account_id}`, the hub's view through the daemon)
 * and hands the answers here: each named account takes the re-read
 * collectors, "Refreshing…" mark, last refresh and last fallback, every
 * device's, and keeps its windows and facts, which their own events update.
 *
 * A refresh this page saw start on this daemon and not yet finish keeps its
 * mark even when the re-read lacks it: the hub hears of it on this device's
 * next push, the page heard of it already. `applied` is false when an
 * account the event names is not in the state, or was not re-read (a new
 * registry account, or one removed): the caller then re-reads the list.
 */
export function applyDeviceStatus(
  state: AccountLimitsState,
  event: AccountLimitsDeviceStatusUpdated,
  reread: readonly AccountLimits[],
  receivedAtMs: number,
): UpdateResult {
  const byId = new Map(reread.map(account => [account.account_id, account]));
  let next = state;
  for (const accountId of event.accounts) {
    const fresh = byId.get(accountId);
    if (fresh === undefined) return { state, applied: false };
    const ownRunOpen = Object.keys(state.refreshRuns?.[accountId] ?? {}).length > 0;
    const result = withAccount(next, accountId, account => {
      const {
        refreshing: _refreshing,
        last_refresh: _lastRefresh,
        last_fallback: _lastFallback,
        ...rest
      } = account;
      const refreshing = fresh.refreshing ?? (ownRunOpen ? account.refreshing : undefined);
      return {
        ...rest,
        collectors: fresh.collectors,
        ...(refreshing !== undefined ? { refreshing } : {}),
        ...(fresh.last_refresh ? { last_refresh: fresh.last_refresh } : {}),
        ...(fresh.last_fallback ? { last_fallback: fresh.last_fallback } : {}),
      };
    });
    if (!result.applied) return { state, applied: false };
    next = result.state;
  }
  return { state: { ...next, clockOffsetMs: event.now_ms - receivedAtMs }, applied: true };
}

// =============================================================================
// Time-dependent classification (spec § Staleness and presumed resets)
// =============================================================================

/** A window's freshness, as served (`held`, `rolled_over`, `fresh`, `stale`). */
export type WindowFreshness = 'held' | 'rolled_over' | 'fresh' | 'stale';

const WINDOW_FRESHNESS: readonly WindowFreshness[] = ['held', 'rolled_over', 'fresh', 'stale'];

function servedFreshness(window: AccountLimitWindow): WindowFreshness {
  const served = WINDOW_FRESHNESS.find(freshness => freshness === window.freshness);
  // A spelling a later server adds reads as the conservative "stale".
  return served ?? 'stale';
}

/**
 * The window's freshness at `nowMs`: as served, except that a window whose
 * reset has passed since it was observed has rolled over, which happens while
 * the page is open without any new observation.
 */
export function windowFreshnessAt(window: AccountLimitWindow, nowMs: number): WindowFreshness {
  const reset = window.reset_at_ms;
  if (reset !== null && reset <= nowMs && window.observed_at_ms < reset) {
    return 'rolled_over';
  }
  return servedFreshness(window);
}

/** The window's used share at `nowMs`: the presumed 0 once it has rolled over. */
export function windowUsedPercentAt(window: AccountLimitWindow, nowMs: number): number | null {
  return windowFreshnessAt(window, nowMs) === 'rolled_over' ? 0 : window.used_percent;
}

/** The window's status at `nowMs`: `unknown` once it has rolled over. */
export function windowStatusAt(window: AccountLimitWindow, nowMs: number): string {
  return windowFreshnessAt(window, nowMs) === 'rolled_over' ? 'unknown' : window.status;
}

/**
 * Whether the window is an `overage` that says extra usage is not available:
 * served `limited` (the provider's `rejected`). It is never a limit the
 * account waits for (`ah_account_limits::is_extra_usage_unavailable`;
 * AL-INVALID-FIX), so the card says so instead of drawing a limited meter.
 */
export function isExtraUsageUnavailable(window: AccountLimitWindow): boolean {
  return window.window_kind === 'overage' && window.status === 'limited';
}

/** Whether the window is a balance (`credits`) rather than a share of a limit. */
export function isBalanceWindow(window: AccountLimitWindow): boolean {
  return window.window_kind === 'credits';
}

/**
 * The scope of an account's banked-reset row (AL27; spec § "Banked resets";
 * `ah_rest_api_contract::RESET_CREDITS_SCOPE`): a `credits` window whose
 * `limit_value` is the number of rate-limit resets the provider holds banked.
 */
export const RESET_CREDITS_SCOPE = 'reset_credits';

/**
 * The scope of an account's banked-expiry row (CLD-M10, AL-AREQ17;
 * `ah_rest_api_contract::RESET_CREDITS_EXPIRY_SCOPE`): every banked reset in
 * `limit_value` and the soonest expiry in `reset_at_ms`.
 */
export const RESET_CREDITS_EXPIRY_SCOPE = 'reset_credits_expiry';

/** Whether the window is the account's banked-reset row (AL27). */
export function isResetCreditsWindow(window: AccountLimitWindow): boolean {
  return window.window_kind === 'credits' && window.scope === RESET_CREDITS_SCOPE;
}

/** Whether the window is the account's banked-expiry row (CLD-M10). */
export function isResetCreditsExpiryWindow(window: AccountLimitWindow): boolean {
  return window.window_kind === 'credits' && window.scope === RESET_CREDITS_EXPIRY_SCOPE;
}

/** Whether the window is either banked-reset row: a count, never a balance. */
export function isBankedResetRow(window: AccountLimitWindow): boolean {
  return isResetCreditsWindow(window) || isResetCreditsExpiryWindow(window);
}

/**
 * An account's bankable resets as the card and the dense table show them
 * (AL27): one form for every provider (`AccountResetCredits`).
 */
export interface BankedResetsModel {
  /** Resets usable now: Codex's banked count, Claude's usable grant(s); 0 is a reading. */
  count: number;
  /** When the next reset becomes available (Unix ms), when stated and none is usable now. */
  nextAvailableAtMs: number | null;
  /** The windows a reset clears (`five_hour`, `five_hour,seven_day`), when stated. */
  window: string | null;
  /**
   * `3 banked` (Codex), `1 available` / `next: 18:00` / `0 available` (Claude),
   * or `2 banked · expires 18:00` (Claude's grants, CLD-M10).
   */
  label: string;
  /** Every banked reset, usable now or not (Claude's grants); `null` when not stated. */
  bankedCount: number | null;
  /** When the soonest banked reset expires (Unix ms); `null` when not stated. */
  expiresAtMs: number | null;
  /** The provider's field mapping is confirmed; `false` while it is U (Claude). */
  confirmed: boolean;
  /** It was not read within its freshness budget. */
  stale: boolean;
  /** How long ago it was read: `20m ago`. */
  age: string;
  /** Where it was read: `proxy`, `provider API`, `browser`. */
  source: string;
}

/**
 * The limit providers that have bankable resets (AL27; spec § "Banked
 * resets"): Codex (`openai-chatgpt`, its banked count) and Claude
 * (`anthropic`, its usable grant).
 */
const BANKABLE_RESET_PROVIDERS: ReadonlySet<string> = new Set(['anthropic', 'openai-chatgpt']);

/**
 * Whether accounts of `limitProvider` have bankable resets, so that an
 * account of it without a reading is "not observed yet" rather than "no such
 * feature" (spec § WebUI dashboard, "Dense table", the Bankable column).
 */
export function providerHasBankableResets(limitProvider: string): boolean {
  return BANKABLE_RESET_PROVIDERS.has(limitProvider);
}

/**
 * The account's bankable resets at `nowMs` (AL27), by the contract's rule
 * (`AccountResetCredits::of`): the banked-reset row of `windows`, whose
 * count must be a whole number of at least 0. The row is read rather than
 * `reset_credits`, so that a `window_updated` event (which updates only the
 * windows) moves it; the served field stands in when the windows lack the
 * row. `null` for an account with no such reading: one whose provider has no
 * such feature, or (see {@link providerHasBankableResets}) one whose provider
 * has it and whose count was not observed yet.
 */
export function bankedResetsOf(
  account: AccountLimits,
  nowMs: number,
  clock: ClockFormat = {},
): BankedResetsModel | null {
  const row = account.windows.find(isResetCreditsWindow);
  const served = account.reset_credits;
  const count = row ? row.limit_value : (served?.available_count ?? null);
  if (count === null || !Number.isInteger(count) || count < 0) return null;
  const observedAt = row ? row.observed_at_ms : (served?.observed_at_ms ?? nowMs);
  const freshness = row ? windowFreshnessAt(row, nowMs) : served?.freshness;
  const source = row ? row.source : (served?.source ?? '');
  const next = (row ? row.reset_at_ms : served?.next_available_at_ms) ?? null;
  const window = (row ? row.label : served?.window) ?? null;
  const codex = account.limit_provider === 'openai-chatgpt';
  let label = codex
    ? format(
        tn(
          '{$count} banked',
          '{$count} banked',
          { count },
          { comment: 'count: banked rate-limit resets' },
        ),
      )
    : format(
        tn(
          '{$count} available',
          '{$count} available',
          { count },
          { comment: 'count: rate-limit resets usable now' },
        ),
      );
  if (count === 0 && next !== null) {
    const at = formatClockTime(next, nowMs, clock);
    label =
      next <= nowMs
        ? format(
            t({
              comment:
                'at: a local clock time such as "18:00" when the next reset became available',
            })`next: ${at} (passed; not observed since)`,
          )
        : format(
            t({
              comment:
                'at: a local clock time such as "18:00" when the next reset becomes available',
            })`next: ${at}`,
          );
  }
  // Claude's grants (CLD-M10): the expiry row read with the same body.
  const expiryRow = row
    ? account.windows.find(
        w => isResetCreditsExpiryWindow(w) && w.observed_at_ms === row.observed_at_ms,
      )
    : undefined;
  const bankedRaw = expiryRow ? expiryRow.limit_value : (served?.banked_count ?? null);
  const bankedCount =
    bankedRaw !== null && Number.isInteger(bankedRaw) && bankedRaw >= 0 ? bankedRaw : null;
  const expiresAtMs =
    bankedCount !== null && bankedCount > 0
      ? ((expiryRow ? expiryRow.reset_at_ms : served?.expires_at_ms) ?? null)
      : null;
  if (bankedCount !== null) {
    label = format(
      tn(
        '{$bankedCount} banked',
        '{$bankedCount} banked',
        { bankedCount },
        { comment: 'bankedCount: banked rate-limit resets' },
      ),
    );
    if (expiresAtMs !== null) {
      const at = formatClockTime(expiresAtMs, nowMs, clock);
      label +=
        ' · ' +
        (expiresAtMs <= nowMs
          ? format(t({ comment: 'at: a local clock time such as "18:00"' })`expired ${at}`)
          : format(t({ comment: 'at: a local clock time such as "18:00"' })`expires ${at}`));
    }
    if (count > 0) {
      label +=
        ' · ' +
        format(
          tn(
            '{$count} usable',
            '{$count} usable',
            { count },
            { comment: 'count: banked rate-limit resets usable now' },
          ),
        );
    }
  }
  return {
    count,
    nextAvailableAtMs: count === 0 ? next : null,
    window,
    label,
    bankedCount,
    expiresAtMs,
    confirmed: served?.confirmed ?? codex,
    stale: freshness === 'stale',
    age: formatAge(Math.max(0, nowMs - observedAt)),
    source: sourceLabel(source),
  };
}

/**
 * The account's availability at `nowMs`. As served, except that an account
 * the server reported held until a time that has now passed is available
 * (its held windows have rolled over; spec § Availability).
 */
export function availabilityAt(account: AccountLimits, nowMs: number): AccountAvailability {
  return servedAvailabilityAt(account.availability, nowMs);
}

function servedAvailabilityAt(served: AccountAvailability, nowMs: number): AccountAvailability {
  if (served.state === 'at' && served.available_at_ms !== null && served.available_at_ms <= nowMs) {
    return { state: 'now', available_at_ms: null, reason: null, stale: false };
  }
  return served;
}

/**
 * The highest used share among the account's windows at `nowMs`; credits
 * balances are not shares and are left out (as in `ah credentials status`).
 * `null` when no window reports a share.
 */
export function peakUsedPercentAt(account: AccountLimits, nowMs: number): number | null {
  let peak: number | null = null;
  // AL48: a superseded 5-hour row is no reading (spec § "Accounts with no
  // 5-hour limit", "Soonest available").
  for (const window of shownWindows(account)) {
    if (isBalanceWindow(window)) continue;
    const used = windowUsedPercentAt(window, nowMs);
    if (used !== null && (peak === null || used > peak)) peak = used;
  }
  return peak;
}

// =============================================================================
// Pacing and the 5-hour underutilization score (AL28, AL-WEBUI-SORT)
// =============================================================================
//
// The arithmetic of `ah_account_limits::pacing` (spec § "Pacing and the
// underutilization score"), evaluated here over the windows at the render
// time. The server serves the same figures as `pacing`, computed at the
// list's `now_ms`; the page evaluates the rule itself so that the order
// follows time (the expected share grows every second) and `window_updated`
// events (which carry windows, not the pacing), and so that it works against a
// server that predates the field. The shared vectors
// (`crates/ah-account-limits/tests/fixtures/pacing/vectors.json`) are checked
// against both implementations.

/**
 * The floor of the elapsed time the score divides by: one minute
 * (`ah_account_limits::MIN_PACING_ELAPSED_MS`), so a request in the first
 * seconds of a window does not score near +infinity.
 */
export const MIN_PACING_ELAPSED_MS = MINUTE_MS;

/** How an account's 5-hour pace reads: a finite score, unknown, or depleted (+infinity). */
export type PacingState = 'paced' | 'unknown' | 'depleted';

/**
 * The window the score is computed on (AL48): `weekly` for an account whose
 * 5-hour limit is absent, `rolling_5h` for every other account.
 */
export type PacingBasis = 'rolling_5h' | 'weekly';

/** An account's pacing at one moment (the served `AccountPacing`, evaluated here). */
export interface PacingModel {
  state: PacingState;
  /** `usedFraction / expectedFraction`, 0 when nothing is used; `null` unless `paced`. */
  score: number | null;
  /** The account-wide 5-hour window's used share, 0-1; `null` without one. */
  usedFraction: number | null;
  /** The elapsed share of the 5-hour window the score divides by (floored, clamped to 1). */
  expectedFraction: number | null;
  /** `rolling_5h` or `weekly` for a depleted account. */
  depletedWindow: 'rolling_5h' | 'weekly' | null;
  /** The earliest reset still ahead (banked-reset row excluded), Unix ms. */
  nearestResetAtMs: number | null;
  /**
   * The window `score`, `usedFraction` and `expectedFraction` are read from
   * (AL48): `weekly` for an account with no 5-hour limit.
   */
  basis: PacingBasis;
}

const FIVE_HOURS_SECONDS = 18_000;
const SEVEN_DAYS_SECONDS = 604_800;
const ONE_DAY_SECONDS = 86_400;

/**
 * A window's length in ms: its stated `window_seconds` (when above 0), else
 * the kind's period (`rolling_5h` 5 h, `weekly` 7 d, `daily` 1 d); `null` for a
 * kind with no fixed period and no stated length.
 */
export function windowLengthMs(kind: string, windowSeconds: number | null): number | null {
  let seconds: number | null = windowSeconds !== null && windowSeconds > 0 ? windowSeconds : null;
  if (seconds === null) {
    if (kind === 'rolling_5h') seconds = FIVE_HOURS_SECONDS;
    else if (kind === 'weekly') seconds = SEVEN_DAYS_SECONDS;
    else if (kind === 'daily') seconds = ONE_DAY_SECONDS;
  }
  return seconds === null ? null : seconds * SECOND_MS;
}

/** `now - (reset - length)`: how much of the window has elapsed, in ms. */
function elapsedInWindowMs(resetAtMs: number, lengthMs: number, nowMs: number): number {
  return nowMs - (resetAtMs - lengthMs);
}

/**
 * Where the ideal-burn marker of `window` sits at `nowMs`, 0-1: the elapsed
 * share of the window (`expected_pct = elapsed / length × 100`). Unfloored,
 * unlike the score's divisor. `null` without a reset time or a known length,
 * and once the window has rolled over (the next window's start is not known).
 */
export function expectedFractionAt(window: AccountLimitWindow, nowMs: number): number | null {
  if (window.reset_at_ms === null || windowFreshnessAt(window, nowMs) === 'rolled_over') {
    return null;
  }
  const lengthMs = windowLengthMs(window.window_kind, window.window_seconds);
  if (lengthMs === null) return null;
  const share = elapsedInWindowMs(window.reset_at_ms, lengthMs, nowMs) / lengthMs;
  return Math.min(1, Math.max(0, share));
}

/** Whether `window` is depleted at `nowMs`: `limited`, or at least 100 % used. */
export function isWindowDepletedAt(window: AccountLimitWindow, nowMs: number): boolean {
  const used = windowUsedPercentAt(window, nowMs);
  return (
    windowStatusAt(window, nowMs) === 'limited' ||
    (used !== null && Number.isFinite(used) && used >= 100)
  );
}

/**
 * The earliest reset after `nowMs` among `windows`, leaving out the
 * banked-reset row (its time is a claimable reset's, not a limit's); `null`
 * when none is ahead.
 */
export function nearestResetAtMs(windows: AccountLimitWindow[], nowMs: number): number | null {
  let nearest: number | null = null;
  for (const window of windows) {
    if (isBankedResetRow(window)) continue;
    const reset = window.reset_at_ms;
    if (reset !== null && reset > nowMs && (nearest === null || reset < nearest)) nearest = reset;
  }
  return nearest;
}

// =============================================================================
// Accounts with no 5-hour limit (AL48; spec § "Accounts with no 5-hour
// limit")
// =============================================================================
//
// The server derives the state from its marker rows and serves it as
// `five_hour_limit`; the page reads it and never derives it. When it is
// `absent` (a verified Ultra account), the account-wide `rolling_5h` row is
// superseded: a current server leaves it out of `windows`, but a hub that
// predates AL48 relaying to this page, or a list read before a flip, may
// still carry it. Every rule below reads the windows through
// {@link windowsInForce}, so the superseded row is left out in one place and
// is never read as a share, a 0 % or a 100 %. `unknown` (`signals_disagree`
// included) and a missing `five_hour_limit` read as before AL48.

/** Whether `limit` says the provider enforces no 5-hour limit on the account. */
export function isFiveHourLimitAbsent(limit: AccountFiveHourLimit | null | undefined): boolean {
  return limit?.state === 'absent';
}

/** Whether `account`'s 5-hour limit is absent (a verified account; the weekly limit binds alone). */
export function fiveHourAbsent(account: AccountLimits): boolean {
  return isFiveHourLimitAbsent(account.five_hour_limit);
}

/** Whether `window` is the account-wide 5-hour row. */
function isAccountWideFiveHour(window: AccountLimitWindow): boolean {
  return window.window_kind === 'rolling_5h' && window.scope === '';
}

/**
 * Whether `window` is a 5-hour-limit marker row (kind `other`, scope
 * `five_hour_limit/…`; `ah_account_limits::is_five_hour_limit_marker`). A
 * current server never serves one; a hub that predates AL48 serves it as an
 * ordinary `other` window, and the page still shows none.
 */
export function isFiveHourLimitMarker(window: AccountLimitWindow): boolean {
  return window.window_kind === 'other' && window.scope.startsWith('five_hour_limit/');
}

/**
 * `windows` without any 5-hour-limit marker row and, when `limit` is
 * absent, without the superseded account-wide 5-hour row. Scoped 5-hour
 * windows are kept.
 */
export function windowsInForce(
  windows: AccountLimitWindow[],
  limit: AccountFiveHourLimit | null | undefined,
): AccountLimitWindow[] {
  const absent = isFiveHourLimitAbsent(limit);
  return windows.filter(
    window => !isFiveHourLimitMarker(window) && !(absent && isAccountWideFiveHour(window)),
  );
}

/** The windows of `account` every rule reads ({@link windowsInForce}). */
export function shownWindows(account: AccountLimits): AccountLimitWindow[] {
  return windowsInForce(account.windows, account.five_hour_limit);
}

/** The account-wide window of `kind` (scope `""`), if the account has one. */
function accountWideWindow(
  windows: AccountLimitWindow[],
  kind: 'rolling_5h' | 'weekly',
): AccountLimitWindow | undefined {
  return windows.find(window => window.window_kind === kind && window.scope === '');
}

/**
 * The account's pacing at `nowMs` (spec § "Pacing and the underutilization
 * score"): `u / e` over its account-wide 5-hour window, with `e` the elapsed
 * share floored at one minute and clamped to 1; 0 when nothing is used;
 * `depleted` when the 5-hour or weekly account-wide window is; `unknown`
 * without a 5-hour reading. The arithmetic of `ah_account_limits::pacing`.
 *
 * AL48: when `fiveHourLimit` is absent the weekly window is the sole
 * binding: the same arithmetic over the account-wide weekly window
 * (`basis: 'weekly'`), depleted only when the weekly window is, and the
 * superseded 5-hour row left out of every figure, the nearest reset
 * included (`ah_account_limits::pacing_with`).
 */
export function pacingOf(
  windows: AccountLimitWindow[],
  nowMs: number,
  fiveHourLimit?: AccountFiveHourLimit | null,
): PacingModel {
  const inForce = windowsInForce(windows, fiveHourLimit);
  const basis: PacingBasis = isFiveHourLimitAbsent(fiveHourLimit) ? 'weekly' : 'rolling_5h';
  const nearestResetAt = nearestResetAtMs(inForce, nowMs);
  const fiveHour = accountWideWindow(inForce, 'rolling_5h');
  const weekly = accountWideWindow(inForce, 'weekly');
  // The window the score is read from: the 5-hour one, or the weekly one
  // when it binds alone.
  const binding = basis === 'weekly' ? weekly : fiveHour;
  const used = binding ? windowUsedPercentAt(binding, nowMs) : null;
  const usedFraction = used !== null && Number.isFinite(used) ? Math.max(0, used) / 100 : null;

  let depletedWindow: PacingModel['depletedWindow'] = null;
  if (fiveHour && isWindowDepletedAt(fiveHour, nowMs)) depletedWindow = 'rolling_5h';
  else if (weekly && isWindowDepletedAt(weekly, nowMs)) depletedWindow = 'weekly';

  let expectedFraction: number | null = null;
  if (binding && binding.reset_at_ms !== null) {
    const lengthMs = windowLengthMs(binding.window_kind, binding.window_seconds);
    if (lengthMs !== null) {
      const elapsed = Math.max(
        elapsedInWindowMs(binding.reset_at_ms, lengthMs, nowMs),
        MIN_PACING_ELAPSED_MS,
      );
      expectedFraction = Math.min(elapsed / lengthMs, 1);
    }
  }

  let state: PacingState;
  let score: number | null = null;
  if (depletedWindow !== null) {
    state = 'depleted';
  } else if (usedFraction === 0) {
    state = 'paced';
    score = 0;
  } else if (usedFraction !== null && expectedFraction !== null) {
    state = 'paced';
    score = usedFraction / expectedFraction;
  } else {
    state = 'unknown';
  }
  return {
    state,
    score,
    usedFraction,
    expectedFraction,
    depletedWindow,
    nearestResetAtMs: nearestResetAt,
    basis,
  };
}

const PACING_RANK: Record<PacingState, number> = { paced: 0, unknown: 1, depleted: 2 };

/**
 * The underutilization order (`ah_account_limits::pacing_order`): finite
 * scores ascending, then unknown, then depleted. Equal elements compare
 * equal; callers break ties by account id.
 */
export function comparePacing(a: PacingModel, b: PacingModel): number {
  const rank = PACING_RANK[a.state] - PACING_RANK[b.state];
  if (rank !== 0) return rank;
  return a.score !== null && b.score !== null ? a.score - b.score : 0;
}

// =============================================================================
// The depleted groups and the by-provider order (AL45, operator request
// 2026-11-02; spec § "Pacing and the underutilization score", "Order" and
// "The other orders")
// =============================================================================
//
// `ah_account_limits::depletion_key`, `depleted_order` and
// `provider_member_order`, evaluated here at the render time like the pacing.
// The shared vectors
// (`crates/ah-account-limits/tests/fixtures/pacing/order_vectors.json`) are
// checked against both implementations.

/** The figures the depleted-group and by-provider orders read. */
export interface DepletionKey {
  /**
   * `weekly` when the account-wide weekly window is depleted, whatever the
   * 5-hour window reads; `rolling_5h` when only the 5-hour window is; `null`
   * when neither is. (Unlike {@link PacingModel.depletedWindow}, which names
   * `rolling_5h` when both are.)
   */
  group: 'weekly' | 'rolling_5h' | null;
  /** The depleted window's `reset_at_ms`; `null` when none is stated or nothing is depleted. */
  resetAtMs: number | null;
  /** `100 - used_percent` of the weekly window (a negative share counts as 0); `null` without one. */
  weeklyRemainingPercent: number | null;
}

/**
 * The {@link DepletionKey} of `windows` at `nowMs` (a rolled-over window is
 * not depleted). AL48: with `fiveHourLimit` absent the superseded 5-hour row
 * is left out, so the account is weekly-depleted or not depleted, never
 * 5h-depleted (`ah_account_limits::depletion_key_with`).
 */
export function depletionKeyOf(
  windows: AccountLimitWindow[],
  nowMs: number,
  fiveHourLimit?: AccountFiveHourLimit | null,
): DepletionKey {
  const inForce = windowsInForce(windows, fiveHourLimit);
  const fiveHour = accountWideWindow(inForce, 'rolling_5h');
  const weekly = accountWideWindow(inForce, 'weekly');
  let group: DepletionKey['group'] = null;
  let resetAtMs: number | null = null;
  if (weekly && isWindowDepletedAt(weekly, nowMs)) {
    group = 'weekly';
    resetAtMs = weekly.reset_at_ms;
  } else if (fiveHour && isWindowDepletedAt(fiveHour, nowMs)) {
    group = 'rolling_5h';
    resetAtMs = fiveHour.reset_at_ms;
  }
  const weeklyUsed = weekly ? windowUsedPercentAt(weekly, nowMs) : null;
  const weeklyRemainingPercent =
    weeklyUsed !== null && Number.isFinite(weeklyUsed) ? 100 - Math.max(0, weeklyUsed) : null;
  return { group, resetAtMs, weeklyRemainingPercent };
}

const DEPLETED_GROUP_RANK = { weekly: 0, rolling_5h: 1, none: 2 } as const;

/**
 * The order inside the depleted accounts (`ah_account_limits::depleted_order`):
 * weekly-depleted first by the weekly reset soonest, then 5-hour-depleted by
 * the 5-hour reset soonest, no stated reset last in its group. Two accounts
 * that are not depleted compare equal; callers break ties by account id.
 */
export function compareDepleted(a: DepletionKey, b: DepletionKey): number {
  const rank = DEPLETED_GROUP_RANK[a.group ?? 'none'] - DEPLETED_GROUP_RANK[b.group ?? 'none'];
  if (rank !== 0) return rank;
  return compareOptional(a.resetAtMs, b.resetAtMs);
}

/**
 * The order of one provider's accounts in the by-provider order
 * (`ah_account_limits::provider_member_order`): {@link compareDepleted}'s
 * groups first, then the rest by the weekly remaining share, most first, no
 * weekly reading last. Callers break ties by account id.
 */
export function compareProviderMembers(a: DepletionKey, b: DepletionKey): number {
  const depleted = compareDepleted(a, b);
  if (depleted !== 0 || a.group !== null) return depleted;
  const [ra, rb] = [a.weeklyRemainingPercent, b.weeklyRemainingPercent];
  // Descending: the most remaining first, a missing reading last.
  if (ra !== null && rb !== null) return rb - ra;
  return ra === rb ? 0 : ra !== null ? -1 : 1;
}

// =============================================================================
// The ETA to a limit (AL44; spec § "Pacing and the underutilization score",
// "The ETA to a limit")
// =============================================================================
//
// The arithmetic of `ah_account_limits::limit_eta`, evaluated at the render
// time for the reason the pacing is: the projection moves with the clock and
// `window_updated` carries windows only. The shared vectors
// (`crates/ah-account-limits/tests/fixtures/pacing/eta_vectors.json`) are
// checked against both implementations.

/** When a window runs out at the current burn rate, in classes (the served `AccountLimitEta.state`). */
export type LimitEtaState = 'exhausts_at' | 'not_before_reset' | 'limited' | 'idle' | 'unknown';

/** One window's ETA to its limit. */
export interface LimitEta {
  state: LimitEtaState;
  /** `exhausts_at`: the projected exhaustion; `limited`: the reset, when known; else `null`. Unix ms. */
  atMs: number | null;
}

/**
 * The ETA to the limit of `window` at `nowMs`: the burn since the window
 * opened (`reset_at - length`) reaches 100 % at `start + max(now - start,
 * 1 min) / u`; `exhausts_at` before the reset, else `not_before_reset`. A
 * depleted window is `limited` until its reset, `u = 0` (a presumed reset
 * included) is `idle`, and a window with no share, or a share without a reset
 * time or a known length, is `unknown`.
 */
export function limitEtaOf(window: AccountLimitWindow, nowMs: number): LimitEta {
  if (isWindowDepletedAt(window, nowMs)) return { state: 'limited', atMs: window.reset_at_ms };
  const used = windowUsedPercentAt(window, nowMs);
  if (used === null || !Number.isFinite(used)) return { state: 'unknown', atMs: null };
  const usedFraction = Math.max(0, used) / 100;
  if (usedFraction === 0) return { state: 'idle', atMs: null };
  const lengthMs = windowLengthMs(window.window_kind, window.window_seconds);
  if (window.reset_at_ms === null || lengthMs === null) return { state: 'unknown', atMs: null };
  const startMs = window.reset_at_ms - lengthMs;
  const elapsedMs = Math.max(nowMs - startMs, MIN_PACING_ELAPSED_MS);
  // Rounded to the millisecond as the server rounds, so a projection that
  // lands on the reset within floating-point error reads as the reset.
  const exhaustedAtMs = startMs + Math.round(elapsedMs / usedFraction);
  return exhaustedAtMs >= window.reset_at_ms
    ? { state: 'not_before_reset', atMs: null }
    : { state: 'exhausts_at', atMs: exhaustedAtMs };
}

/** The ETAs of an account's two account-wide windows (the served `AccountLimitEtas`). */
export interface LimitEtas {
  /** `null` without the window, and for an account whose 5-hour limit is absent (AL48). */
  rolling_5h: LimitEta | null;
  weekly: LimitEta | null;
}

/**
 * {@link limitEtaOf} of the account-wide 5-hour and weekly windows of
 * `windows` at `nowMs` (`ah_account_limits::limit_etas_with`). AL48: with
 * `fiveHourLimit` absent there is no 5-hour ETA, only the weekly one.
 */
export function limitEtasOf(
  windows: AccountLimitWindow[],
  nowMs: number,
  fiveHourLimit?: AccountFiveHourLimit | null,
): LimitEtas {
  const inForce = windowsInForce(windows, fiveHourLimit);
  const fiveHour = accountWideWindow(inForce, 'rolling_5h');
  const weekly = accountWideWindow(inForce, 'weekly');
  return {
    rolling_5h: fiveHour ? limitEtaOf(fiveHour, nowMs) : null,
    weekly: weekly ? limitEtaOf(weekly, nowMs) : null,
  };
}

// =============================================================================
// Sorting, filtering and grouping
// =============================================================================

/**
 * How the page orders accounts (AL28 adds the first four; the set is open:
 * a new key needs a comparator in {@link compareAccounts}, an entry in
 * {@link SORT_OPTIONS}, and nothing else):
 * - `underutilization` (the default): the 5-hour underutilization score,
 *   most underutilized first; unknown, then depleted, last: weekly-depleted
 *   by the weekly reset, then 5-hour-depleted by the 5-hour reset (AL45);
 * - `nearest_reset`: the soonest reset of any window first; none last;
 * - `alphabetical`: by account id;
 * - `account_age`: the oldest registry account first; unknown age last;
 * - `availability`: soonest available (AL5);
 * - `provider`: grouped by limit provider (AL5); within one, weekly-depleted
 *   by the weekly reset, then 5-hour-depleted by the 5-hour reset, then the
 *   most weekly remaining first (AL45).
 */
export type AccountLimitsSortMode =
  | 'underutilization'
  | 'nearest_reset'
  | 'alphabetical'
  | 'account_age'
  | 'availability'
  | 'provider';

/** The order the page opens in when no choice was saved. */
export const DEFAULT_SORT: AccountLimitsSortMode = 'underutilization';

/** The sort choices, in the order the control lists them. */
export const SORT_OPTIONS: ReadonlyArray<{ value: AccountLimitsSortMode; label: string }> = [
  {
    value: 'underutilization',
    get label() {
      return format(t`5h underutilization`);
    },
  },
  {
    value: 'nearest_reset',
    get label() {
      return format(t`Nearest reset`);
    },
  },
  {
    value: 'alphabetical',
    get label() {
      return format(t({ ctx: 'sort order' })`Alphabetical`);
    },
  },
  {
    value: 'account_age',
    get label() {
      return format(t`Account age (oldest first)`);
    },
  },
  {
    value: 'availability',
    get label() {
      return format(t`Soonest available`);
    },
  },
  {
    value: 'provider',
    get label() {
      return format(t({ ctx: 'sort order' })`By provider`);
    },
  },
];

/**
 * The browser-storage key of the chosen sort: the WebUI keeps its
 * preferences in `localStorage` (as the theme does, `ThemeContext.tsx`).
 */
export const SORT_STORAGE_KEY = 'agent-harbor.account-limits.sort';

/**
 * The sort a stored preference names; the default for nothing stored, or for
 * a value this page does not know (a later page's key, or an edited one).
 */
export function parseSortPreference(stored: string | null | undefined): AccountLimitsSortMode {
  const known = SORT_OPTIONS.find(option => option.value === stored);
  return known ? known.value : DEFAULT_SORT;
}

/** A total order of strings: code-unit order, as the server's `Ord` of strings. */
function compareText(a: string, b: string): number {
  return a < b ? -1 : a > b ? 1 : 0;
}

/** A total order of account ids ({@link compareText}). */
function compareIds(a: AccountLimits, b: AccountLimits): number {
  return compareText(a.account_id, b.account_id);
}

/** Ascending by a key, a missing key last. */
function compareOptional(a: number | null | undefined, b: number | null | undefined): number {
  const aKnown = a !== null && a !== undefined;
  const bKnown = b !== null && b !== undefined;
  if (aKnown && bKnown) return a - b;
  return aKnown === bKnown ? 0 : aKnown ? -1 : 1;
}

/**
 * Compare two accounts in `sort` at `nowMs`; ties fall to the account id, so
 * every order is total and deterministic. `provider` compares the limit
 * provider id first; the page's grouping by label is {@link toDashboardModel}'s.
 */
export function compareAccounts(
  sort: AccountLimitsSortMode,
  a: AccountLimits,
  b: AccountLimits,
  nowMs: number,
): number {
  let order = 0;
  switch (sort) {
    case 'underutilization':
      // AL48: a weekly-scored account (no 5-hour limit) is ranked on the
      // same scale as the 5-hour-scored ones, interleaved by score.
      order =
        comparePacing(accountPacingOf(a, nowMs), accountPacingOf(b, nowMs)) ||
        compareDepleted(accountDepletionKeyOf(a, nowMs), accountDepletionKeyOf(b, nowMs));
      break;
    case 'nearest_reset':
      order = compareOptional(
        nearestResetAtMs(shownWindows(a), nowMs),
        nearestResetAtMs(shownWindows(b), nowMs),
      );
      break;
    case 'account_age':
      order = compareOptional(a.created_at_ms, b.created_at_ms);
      break;
    case 'availability':
      return compareByAvailability(a, b, nowMs);
    case 'provider':
      // The provider id, as `ah_account_limits_hub::dense::sort_accounts`;
      // the page lays the groups out by label (`toDashboardModel`).
      order =
        compareText(a.limit_provider, b.limit_provider) ||
        compareProviderMembers(accountDepletionKeyOf(a, nowMs), accountDepletionKeyOf(b, nowMs));
      break;
    case 'alphabetical':
      break;
  }
  return order !== 0 ? order : compareIds(a, b);
}

/** {@link pacingOf} of `account`, its served 5-hour limit applied (AL48). */
export function accountPacingOf(account: AccountLimits, nowMs: number): PacingModel {
  return pacingOf(account.windows, nowMs, account.five_hour_limit);
}

// ---------------------------------------------------------------------------
// Weekly expiry and the latest binding (MAS-AREQ7)
// ---------------------------------------------------------------------------
//
// The arithmetic of `ah_account_limits::weekly_expiry` over the account-wide
// weekly window (the 5-hour window says nothing about quota that expires at the
// week's end), evaluated at the render time like the pacing so the countdown
// moves with the clock. The shared vectors
// (`crates/ah-account-limits/tests/fixtures/expiry/vectors.json`) are checked in
// both languages. The decision of an account's latest binding is not shown
// here: no API payload carries it (the EWS5 no-wire-change rule), so it is in
// `ah credentials status` on the proxy host and in the proxy's metrics.

/** The days-to-reset buckets, in order: the metric's label set. */
export const DAYS_TO_RESET_BUCKETS = ['0-1', '1-2', '2-4', '4-7', 'unknown'] as const;

/** One of {@link DAYS_TO_RESET_BUCKETS}. */
export type DaysToResetBucket = (typeof DAYS_TO_RESET_BUCKETS)[number];

/**
 * The bucket of `days` to a weekly reset (`ah_account_limits::days_to_reset_bucket`):
 * under one day, one to two, two to four, four to seven (a longer span, a clock
 * skew, is the last), `unknown` for no reset or one not ahead.
 */
export function daysToResetBucket(days: number | null): DaysToResetBucket {
  if (days === null || !Number.isFinite(days) || days <= 0) return 'unknown';
  if (days < 1) return '0-1';
  if (days < 2) return '1-2';
  if (days < 4) return '2-4';
  return '4-7';
}

/** An account's weekly window as the expiry-weighted ordering reads it. */
export interface WeeklyExpiryModel {
  /** When the weekly window resets, Unix ms. */
  resetAtMs: number;
  /** The share of the weekly quota not yet spent, 0-1; null without a usage reading. */
  unspentShare: number | null;
  /** Days to the reset; null when it is not ahead (a rolled-over window). */
  daysToReset: number | null;
  /** {@link daysToResetBucket} of `daysToReset`. */
  bucket: DaysToResetBucket;
}

/**
 * The weekly expiry of `windows` at `nowMs`: the account-wide weekly window
 * with a reset time, or `null` (`ah_account_limits::weekly_expiry`). The unspent
 * share is `1 - used_percent / 100`, clamped, from the usage as shown (a
 * rolled-over window reads as unspent: the presumed 0 %).
 */
export function weeklyExpiryOf(
  windows: AccountLimitWindow[],
  nowMs: number,
): WeeklyExpiryModel | null {
  const weekly = accountWideWindow(windows, 'weekly');
  if (!weekly || weekly.reset_at_ms === null || weekly.reset_at_ms === undefined) return null;
  const used = windowUsedPercentAt(weekly, nowMs);
  const seconds = (weekly.reset_at_ms - nowMs) / 1000;
  const daysToReset = seconds > 0 ? seconds / 86_400 : null;
  return {
    resetAtMs: weekly.reset_at_ms,
    unspentShare: used === null ? null : Math.min(1, Math.max(0, 1 - used / 100)),
    daysToReset,
    bucket: daysToResetBucket(daysToReset),
  };
}

/** What the card says of an account's weekly expiry (MAS-AREQ7). */
export interface ExpiryModel {
  /** The weekly window's reading; null without a weekly reset. */
  weekly: WeeklyExpiryModel | null;
  /** `Weekly reset Thu 18:00 (in 3d 12h)`, `Weekly window rolled over`, or `Weekly reset unknown`. */
  weeklyResetLabel: string;
  /** `70% unspent`, or `unspent share unknown`. */
  unspentLabel: string;
  /**
   * The account's latest binding (EWS10), shown beside the weekly reset and the
   * unspent share; `null` when the answer carries no `latest_binding` (an
   * account never bound through a proxy, or a hub that predates EWS10).
   */
  binding: BindingDecisionModel | null;
}

/**
 * The words the card shows when the weekly-reset ordering decided an account's
 * latest binding (EWS10, `specs/Account-Limits-Dashboard.md` § REST API,
 * "`latest_binding`").
 */
export const ORDERING_DECIDED_LABEL = 'ordering decided this binding';

/** {@link ORDERING_DECIDED_LABEL} in the interface language. */
function orderingDecidedLabel(): string {
  return format(t`ordering decided this binding`);
}

/** What the card says of an account's latest binding (EWS10). */
export interface BindingDecisionModel {
  /** Whether the weekly-reset ordering decided the binding (MAS-AREQ7). */
  orderingDecided: boolean;
  /** {@link ORDERING_DECIDED_LABEL} when the ordering decided it, else `null`: the reason stands alone. */
  orderingLabel: string | null;
  /** The decision reason as the proxy host named it (`policy`, `load_fallback`, …). */
  reason: string;
  /** `reason: load fallback`, or `reason not stated` for an empty reason. */
  reasonLabel: string;
  /** When the binding was made, on the proxy host's clock (Unix ms). */
  atMs: number;
}

/**
 * The card's model of `binding`, or `null` for an absent one. Only the
 * contract's three members are copied (the whitelist projection above). The
 * ordering words need `reset_ordering_decided` to be exactly `true`, so a
 * malformed value never claims a decision the proxy host did not report.
 */
export function toBindingDecisionModel(
  binding: AccountLatestBinding | null | undefined,
): BindingDecisionModel | null {
  if (binding === null || binding === undefined) return null;
  const orderingDecided = binding.reset_ordering_decided === true;
  const reason = typeof binding.reason === 'string' ? binding.reason.trim() : '';
  return {
    orderingDecided,
    orderingLabel: orderingDecided ? orderingDecidedLabel() : null,
    reason,
    reasonLabel: reasonLabelOf(reason),
    atMs: binding.at_ms,
  };
}

/** `reason: load fallback`, or `reason not stated`; the reason is the proxy host's own word. */
function reasonLabelOf(reason: string): string {
  if (reason === '') return format(t`reason not stated`);
  const words = reason.replaceAll('_', ' ');
  return format(
    t({
      comment:
        'words: the proxy host\'s decision reason code, e.g. "load fallback"; not translated',
    })`reason: ${words}`,
  );
}

/** `3d 12h`, `5h 30m` or `45m`: the span to a reset in the card's words. */
export function formatDaysToReset(span: number): string {
  const totalMinutes = Math.max(0, Math.round(span * 24 * 60));

  const d = Math.floor(totalMinutes / (24 * 60));
  const h = Math.floor(totalMinutes / 60) % 24;
  const m = totalMinutes % 60;
  const [days, hours, minutes] = [String(d), String(h), String(m)];
  if (d > 0)
    return format(
      t({ comment: 'days, hours: numbers; d and h abbreviate days and hours' })`${days}d ${hours}h`,
    );
  if (h > 0)
    return format(
      t({
        comment: 'hours, minutes: numbers; h and m abbreviate hours and minutes',
      })`${hours}h ${minutes}m`,
    );
  return format(t({ comment: 'minutes: a number; m abbreviates minutes' })`${minutes}m`);
}

/** The card's expiry lines for `account` at `nowMs`. */
export function toExpiryModel(
  account: AccountLimits,
  nowMs: number,
  clock?: ClockFormat,
): ExpiryModel {
  const weekly = weeklyExpiryOf(account.windows, nowMs);
  let weeklyResetLabel = format(t`Weekly reset unknown`);
  if (weekly !== null) {
    if (weekly.daysToReset === null) {
      weeklyResetLabel = format(t`Weekly window rolled over`);
    } else {
      const at = formatClockTime(weekly.resetAtMs, nowMs, clock);
      const span = formatDaysToReset(weekly.daysToReset);
      weeklyResetLabel = format(
        t({
          comment: 'at: a local clock time such as "Thu 18:00"; span: the time left, e.g. "3d 12h"',
        })`Weekly reset ${at} (in ${span})`,
      );
    }
  }
  let unspentLabel: string;
  if (weekly?.unspentShare === null || weekly?.unspentShare === undefined) {
    unspentLabel = format(t`unspent share unknown`);
  } else {
    const percent = String(Math.round(weekly.unspentShare * 100));
    unspentLabel = format(
      t({ comment: 'percent: a whole number from 0 to 100' })`${percent}% unspent`,
    );
  }
  return {
    weekly,
    weeklyResetLabel,
    unspentLabel,
    binding: toBindingDecisionModel(account.latest_binding),
  };
}

/** {@link depletionKeyOf} of `account`, its served 5-hour limit applied (AL48). */
export function accountDepletionKeyOf(account: AccountLimits, nowMs: number): DepletionKey {
  return depletionKeyOf(account.windows, nowMs, account.five_hour_limit);
}

/** `accounts` in `sort` at `nowMs`, as a new array. */
export function sortAccounts(
  accounts: AccountLimits[],
  sort: AccountLimitsSortMode,
  nowMs: number,
): AccountLimits[] {
  return accounts.slice().sort((a, b) => compareAccounts(sort, a, b, nowMs));
}

/**
 * The availability sort group (spec § Availability, "Sort by soonest
 * availability"): 0 available now and not stale, 1 available now but stale,
 * 2 available at a known time, 3 unknown. Mirrors
 * `ah_account_limits::availability_order`, so the page and the server agree.
 */
export function availabilityGroup(account: AccountLimits, nowMs: number): 0 | 1 | 2 | 3 {
  const availability = availabilityAt(account, nowMs);
  switch (availability.state) {
    case 'now':
      return availability.stale ? 1 : 0;
    case 'at':
      return 2;
    default:
      return 3;
  }
}

/**
 * The "sort by soonest availability" comparator: available-now accounts that
 * are not stale, lowest peak usage first; then stale available-now accounts
 * in the same order; then accounts available at a known time, earliest first;
 * then unknown. Ties fall to the account id, so the order is total.
 */
export function compareByAvailability(a: AccountLimits, b: AccountLimits, nowMs: number): number {
  const groupA = availabilityGroup(a, nowMs);
  const groupB = availabilityGroup(b, nowMs);
  if (groupA !== groupB) return groupA - groupB;
  let within = 0;
  if (groupA === 0 || groupA === 1) {
    within = (peakUsedPercentAt(a, nowMs) ?? 0) - (peakUsedPercentAt(b, nowMs) ?? 0);
  } else if (groupA === 2) {
    within =
      (availabilityAt(a, nowMs).available_at_ms ?? 0) -
      (availabilityAt(b, nowMs).available_at_ms ?? 0);
  }
  if (within !== 0) return within;
  return a.account_id < b.account_id ? -1 : a.account_id > b.account_id ? 1 : 0;
}

/** Accounts in the availability order, as a new array. */
export function sortByAvailability(accounts: AccountLimits[], nowMs: number): AccountLimits[] {
  return accounts.slice().sort((a, b) => compareByAvailability(a, b, nowMs));
}

/** The page's state filter (spec: available, limited, signed out, stale). */
export type AccountStateFilter = 'all' | 'available' | 'limited' | 'signed_out' | 'stale';

/** The filters the page offers. `provider` is a limit provider id, or `all`. */
export interface AccountLimitsFilters {
  provider: string;
  state: AccountStateFilter;
}

export const DEFAULT_FILTERS: AccountLimitsFilters = { provider: 'all', state: 'all' };

/** Whether `account` passes the state filter at `nowMs`. */
export function matchesStateFilter(
  account: AccountLimits,
  filter: AccountStateFilter,
  nowMs: number,
): boolean {
  const availability = availabilityAt(account, nowMs);
  switch (filter) {
    case 'all':
      return true;
    case 'available':
      return availability.state === 'now';
    case 'limited':
      return (
        availability.state === 'at' ||
        (availability.state === 'unknown' && availability.reason === 'limited_reset_unknown')
      );
    case 'signed_out':
      return account.signed_in === 'signed_out' || account.signed_in === 'invalid';
    case 'stale':
      return (
        availability.stale ||
        shownWindows(account).some(window => windowFreshnessAt(window, nowMs) === 'stale')
      );
  }
}

/** The accounts that pass `filters` at `nowMs`, in their input order. */
export function filterAccounts(
  accounts: AccountLimits[],
  filters: AccountLimitsFilters,
  nowMs: number,
): AccountLimits[] {
  return accounts.filter(
    account =>
      (filters.provider === 'all' || account.limit_provider === filters.provider) &&
      matchesStateFilter(account, filters.state, nowMs),
  );
}

/** The distinct limit providers of `accounts`, by label, for the filter. */
export function providerOptions(
  accounts: AccountLimits[],
): Array<{ provider: string; label: string }> {
  const providers = new Set(accounts.map(account => account.limit_provider));
  return [...providers]
    .map(provider => ({ provider, label: providerLabel(provider) }))
    .sort((a, b) => a.label.localeCompare(b.label));
}

// Product and company names, which are not translated; the two descriptive
// labels are localized in providerLabel.
const PROVIDER_LABELS: Record<string, string> = {
  'anthropic-api': 'Anthropic API',
  'openai-chatgpt': 'ChatGPT / Codex',
  'openai-api': 'OpenAI API',
  'google-code-assist': 'Gemini Code Assist',
  'google-api': 'Google AI API',
  'github-copilot': 'GitHub Copilot',
  cursor: 'Cursor',
  xai: 'xAI (Grok)',
  openrouter: 'OpenRouter',
  deepseek: 'DeepSeek',
  moonshot: 'Kimi API Platform',
  'kimi-code': 'Kimi Code',
  zai: 'Z.ai',
  minimax: 'MiniMax',
  qwen: 'Qwen',
};

/** A human label for a limit provider; an unknown id is shown as is. */
export function providerLabel(provider: string): string {
  if (provider === 'anthropic') return format(t`Claude subscription`);
  if (provider === 'unknown') return format(t`Other providers`);
  return PROVIDER_LABELS[provider] ?? provider;
}

/**
 * The dense table's provider icon (AL44): a monogram badge in a hue of its
 * own, named by {@link providerLabel}. Neutral glyphs only, never a
 * provider's logo or brand artwork; the hue only tells providers apart at a
 * glance and is never the sole carrier of meaning (the badge's accessible
 * name is the label).
 */
export interface ProviderMarkModel {
  /** One to two characters: `Cl`, `CG`, `GC`, … */
  monogram: string;
  /** An HSL hue, 0-359; `null` for the neutral grey of a provider without a mark. */
  hue: number | null;
  /** The accessible name and hover text: the provider's label. */
  label: string;
}

const PROVIDER_MARKS: Record<string, { monogram: string; hue: number | null }> = {
  anthropic: { monogram: 'Cl', hue: 22 },
  'anthropic-api': { monogram: 'An', hue: 22 },
  'openai-chatgpt': { monogram: 'CG', hue: 160 },
  'openai-api': { monogram: 'OA', hue: 160 },
  'google-code-assist': { monogram: 'GC', hue: 217 },
  'google-api': { monogram: 'G', hue: 217 },
  'github-copilot': { monogram: 'Co', hue: 270 },
  cursor: { monogram: 'Cu', hue: 200 },
  xai: { monogram: 'xA', hue: 0 },
  openrouter: { monogram: 'OR', hue: 245 },
  deepseek: { monogram: 'DS', hue: 230 },
  moonshot: { monogram: 'Ki', hue: 285 },
  'kimi-code': { monogram: 'KC', hue: 300 },
  zai: { monogram: 'Z', hue: 190 },
  minimax: { monogram: 'MM', hue: 340 },
  qwen: { monogram: 'Qw', hue: 255 },
  unknown: { monogram: '?', hue: null },
};

/**
 * The icon of a limit provider: its mark, or for a provider without one a
 * neutral badge with the first two letters or digits of its id (`?` when it
 * has none).
 */
export function providerMark(provider: string): ProviderMarkModel {
  const known = PROVIDER_MARKS[provider];
  if (known) return { ...known, label: providerLabel(provider) };
  const letters = provider.replace(/[^A-Za-z0-9]/g, '').slice(0, 2);
  return {
    monogram: letters === '' ? '?' : letters.charAt(0).toUpperCase() + letters.slice(1),
    hue: null,
    label: providerLabel(provider),
  };
}

// =============================================================================
// Formatting
// =============================================================================

/**
 * A countdown to a reset: `45s`, `12m 05s`, `4h 05m` (the session-affinity
 * format), and `3d 04h` from a day on, since weekly windows reset days away.
 */
export function formatResetCountdown(ms: number): string {
  const whole = Math.max(0, ms);
  if (whole >= DAY_MS) {
    const days = Math.floor(whole / DAY_MS);
    const hours = Math.floor((whole % DAY_MS) / HOUR_MS);
    const dayCount = String(days);
    const paddedHours = String(hours).padStart(2, '0');
    return format(
      t({
        comment:
          'dayCount, paddedHours: numbers (hours as two digits); d and h abbreviate days and hours',
      })`${dayCount}d ${paddedHours}h`,
    );
  }
  return formatCountdown(whole / SECOND_MS);
}

/**
 * A compact time to a reset for the dense table (AL28): `45s`, `12m`,
 * `2h14m`, `3d6h`. The hours-and-minutes form pads the minutes (`2h05m`).
 */
export function formatCompactDuration(ms: number): string {
  const whole = Math.max(0, ms);
  if (whole < MINUTE_MS) {
    const seconds = String(Math.floor(whole / SECOND_MS));
    return format(
      t({ comment: 'seconds: a number; s abbreviates seconds (compact)' })`${seconds}s`,
    );
  }
  if (whole < HOUR_MS) {
    const minutes = String(Math.floor(whole / MINUTE_MS));
    return format(
      t({ comment: 'minutes: a number; m abbreviates minutes (compact)' })`${minutes}m`,
    );
  }
  if (whole < DAY_MS) {
    const hours = String(Math.floor(whole / HOUR_MS));
    const minutes = String(Math.floor((whole % HOUR_MS) / MINUTE_MS)).padStart(2, '0');
    return format(
      t({
        comment: 'hours, minutes: numbers (minutes as two digits); compact, no space',
      })`${hours}h${minutes}m`,
    );
  }
  const days = String(Math.floor(whole / DAY_MS));
  const dayHours = String(Math.floor((whole % DAY_MS) / HOUR_MS));
  return format(t({ comment: 'days, dayHours: numbers; compact, no space' })`${days}d${dayHours}h`);
}

/** An age as its largest unit: `just now`, `12s ago`, `3m ago`, `2h ago`, `4d ago`. */
export function formatAge(ms: number): string {
  if (ms < 5 * SECOND_MS) return format(t`just now`);
  if (ms < MINUTE_MS) {
    const seconds = String(Math.floor(ms / SECOND_MS));
    return format(t({ comment: 'seconds: a number; s abbreviates seconds' })`${seconds}s ago`);
  }
  if (ms < HOUR_MS) {
    const minutes = String(Math.floor(ms / MINUTE_MS));
    return format(t({ comment: 'minutes: a number; m abbreviates minutes' })`${minutes}m ago`);
  }
  if (ms < DAY_MS) {
    const hours = String(Math.floor(ms / HOUR_MS));
    return format(t({ comment: 'hours: a number; h abbreviates hours' })`${hours}h ago`);
  }
  const days = String(Math.floor(ms / DAY_MS));
  return format(t({ comment: 'days: a number; d abbreviates days' })`${days}d ago`);
}

/** How clock times are formatted. Injectable so tests are deterministic. */
export interface ClockFormat {
  /** An IANA time zone; the browser's own when absent. */
  timeZone?: string;
  /** A BCP 47 locale; the browser's own when absent. */
  locale?: string;
}

/** The local calendar day of `atMs` in `timeZone`, as a sortable number of days. */
function localDayNumber(atMs: number, timeZone: string | undefined): number {
  const parts = new Intl.DateTimeFormat('en-CA', {
    timeZone,
    year: 'numeric',
    month: '2-digit',
    day: '2-digit',
  }).formatToParts(atMs);
  const part = (type: string) => Number(parts.find(entry => entry.type === type)?.value ?? 0);
  return Math.round(Date.UTC(part('year'), part('month') - 1, part('day')) / DAY_MS);
}

/** The local calendar year of `atMs` in `timeZone`. */
function localYear(atMs: number, timeZone: string | undefined): string {
  return new Intl.DateTimeFormat('en-CA', { timeZone, year: 'numeric' }).format(atMs);
}

/**
 * `atMs` as a friendly local time (AL44; the page shows no raw timestamp):
 * `14:05` on the day of `nowMs`; the weekday within six days either way
 * (`Thu 14:05`); otherwise the date (`Oct 19, 14:05`), with the year when it
 * is not the current one (`Oct 19, 2025, 14:05`). In the browser's time zone
 * and locale unless `clock` names others.
 */
export function formatClockTime(atMs: number, nowMs: number, clock: ClockFormat = {}): string {
  const days = Math.abs(
    localDayNumber(atMs, clock.timeZone) - localDayNumber(nowMs, clock.timeZone),
  );
  const sameYear = localYear(atMs, clock.timeZone) === localYear(nowMs, clock.timeZone);
  let date: Intl.DateTimeFormatOptions = {};
  if (days >= 1 && days <= 6) date = { weekday: 'short' };
  else if (days > 6) {
    date = { month: 'short', day: 'numeric', ...(sameYear ? {} : { year: 'numeric' }) };
  }
  const options: Intl.DateTimeFormatOptions = {
    timeZone: clock.timeZone,
    hour: '2-digit',
    minute: '2-digit',
    hourCycle: 'h23',
    ...date,
  };
  return new Intl.DateTimeFormat(clock.locale, options).format(atMs);
}

/**
 * A calendar date as a friendly local date (AL44): `Oct 21`, with the year
 * when it is not the current one (`Oct 21, 2025`). For dates without a time
 * of day (a factor's enrolment, an implausibly distant expiry).
 */
export function formatFriendlyDate(atMs: number, nowMs: number, clock: ClockFormat = {}): string {
  const sameYear = localYear(atMs, clock.timeZone) === localYear(nowMs, clock.timeZone);
  return new Intl.DateTimeFormat(clock.locale, {
    timeZone: clock.timeZone,
    month: 'short',
    day: 'numeric',
    ...(sameYear ? {} : { year: 'numeric' }),
  }).format(atMs);
}

/** The label of a window kind; an unknown kind is shown as is. */
function windowKindLabel(kind: string): string {
  switch (kind) {
    case 'rolling_5h':
      return format(t({ ctx: 'limit window' })`5-hour`);
    case 'weekly':
      return format(t({ ctx: 'limit window' })`Weekly`);
    case 'daily':
      return format(t({ ctx: 'limit window' })`Daily`);
    case 'monthly':
      return format(t({ ctx: 'limit window' })`Monthly`);
    case 'per_minute':
      return format(t({ ctx: 'limit window' })`Per minute`);
    case 'credits':
      return format(t({ ctx: 'limit window' })`Credits`);
    case 'overage':
      return format(t({ ctx: 'limit window' })`Extension usage`);
    case 'other':
      return format(t({ ctx: 'limit window' })`Other`);
    default:
      return kind;
  }
}

/**
 * A window's label: its kind, narrowed by its scope (`Weekly · opus`), with
 * the provider's own name when the kind is `other` and the provider gave one.
 */
export function windowLabel(window: AccountLimitWindow): string {
  const base =
    window.window_kind === 'other' && window.label
      ? window.label
      : windowKindLabel(window.window_kind);
  return window.scope ? `${base} · ${window.scope}` : base;
}

/** A human label for an observation source (spec § `account_limit_windows`.source). */
export function sourceLabel(source: string): string {
  switch (source) {
    case 'proxy_header':
    case 'proxy_body':
      return format(t({ ctx: 'observation source' })`proxy`);
    case 'provider_api':
      return format(t({ ctx: 'observation source' })`provider API`);
    case 'browser_page':
      return format(t({ ctx: 'observation source' })`browser`);
    case 'agent_output':
      return format(t({ ctx: 'observation source' })`agent output`);
    case 'legacy_accounts_toml':
      return format(t({ ctx: 'observation source' })`legacy import`);
    default:
      return source;
  }
}

function formatNumber(value: number): string {
  return Number.isInteger(value) ? String(value) : value.toFixed(2);
}

/**
 * A credits balance (`limit_value`, spec: status `ok`, running out refuses
 * nothing): `50.00 credits`, `12.50 USD`, `unlimited` (no value and the label
 * `unlimited`), or `unknown`. Never a percentage.
 */
export function formatBalance(window: AccountLimitWindow): string {
  if (window.limit_value === null) {
    return window.label === 'unlimited'
      ? format(t({ ctx: 'balance' })`unlimited`)
      : format(t({ ctx: 'balance' })`unknown`);
  }
  const amount = window.limit_value.toFixed(2);
  const unit = window.unit;
  if (!unit || unit === 'credits') {
    return format(
      t({ comment: 'amount: a number with two decimals, e.g. "50.00"' })`${amount} credits`,
    );
  }
  const currency = unit.toUpperCase();
  return format(
    t({
      comment: 'amount: a number with two decimals; currency: a currency or unit code, e.g. "USD"',
    })`${amount} ${currency}`,
  );
}

/** A whole percentage, `72%`. */
function percentText(value: number): string {
  const percent = String(Math.round(value));
  return format(t({ comment: 'percent: a whole number' })`${percent}%`);
}

/** `limited`: a depleted window's word (the dense bar's share and its ETA). */
function limitedWord(): string {
  return format(t({ ctx: 'limit state' })`limited`);
}

/** `reset since`: a window whose reset passed without a reading since. */
function resetSinceLabel(): string {
  return format(t`reset since`);
}

/** `Refreshing…`: a refresh runs (the button, its status, the Refresh all button). */
function refreshingLabel(): string {
  return format(t`Refreshing…`);
}

/** `signed out`: an account the provider reports signed out. */
function signedOutWord(): string {
  return format(t({ ctx: 'account state' })`signed out`);
}

/** `credential refused`: the provider refused the account's credential. */
function credentialRefusedWord(): string {
  return format(t`credential refused`);
}

/** `stale`: a reading older than its freshness budget. */
function staleWord(): string {
  return format(t({ ctx: 'freshness' })`stale`);
}

/** `Browser session`: a credential kind, and the expiry row of one. */
function browserSessionLabel(): string {
  return format(t`Browser session`);
}

/** `refresh failed`: the dense row's word on a failed refresh. */
function refreshFailedWord(): string {
  return format(t`refresh failed`);
}

// =============================================================================
// The render model (secret-free whitelist projection)
// =============================================================================

/** The tone of a meter or badge. The View maps it to the design system's status colors. */
export type LimitTone = 'ok' | 'warning' | 'limited' | 'unknown';

function statusTone(status: string): LimitTone {
  switch (status) {
    case 'ok':
    case 'warning':
    case 'limited':
      return status;
    default:
      return 'unknown';
  }
}

/** One window, ready to draw. */
export interface WindowMeterModel {
  /** `<window_kind>:<scope>`, unique within an account; for test ids and keys. */
  key: string;
  label: string;
  /**
   * `meter` draws a percent bar; `balance` draws a credits balance; `reset`
   * (AL51) is a rolled-over window, drawn as its reset line only: no share,
   * no bar and no status badge.
   */
  display: 'meter' | 'balance' | 'reset';
  freshness: WindowFreshness;
  tone: LimitTone;
  /** Used share 0-100 for the bar width (clamped), or `null` when not reported. */
  barPercent: number | null;
  /** `72%`, `—`; empty for a `balance` or a `reset` (rolled-over) window. */
  percentLabel: string;
  /** `36 / 50 messages`, when the provider gives counts. */
  usedLabel: string | null;
  /** The balance text of a `balance` window. */
  balanceLabel: string | null;
  /**
   * The reset line: `resets in 1h 12m`, `limited until 14:05 (in 22m)`,
   * `reset 14:05 — not observed since`, or `null` with no reset time.
   */
  resetLabel: string | null;
  /** The reset as an absolute clock time, for a tooltip. */
  resetClock: string | null;
}

/** One expiry row of a credential (spec: access, refresh, issued token, session). */
export interface ExpiryRowModel {
  kind: 'access' | 'refresh' | 'issued_token' | 'session';
  label: string;
  /** `in 3d`, `Expired`, `not stated`. */
  value: string;
  severity: UrgencySeverity;
  /** The expiry as a friendly local time (`Thu 15:00`), for the hover text; `null` when not stated. */
  at: string | null;
}

/** One device's credential facts, ready to draw. */
export interface CredentialDeviceModel {
  deviceId: string;
  signedIn: string;
  signedInLabel: string;
  kindLabel: string | null;
  planTier: string | null;
  lastVerifiedLabel: string | null;
  expiries: ExpiryRowModel[];
  factors: Array<{ kindLabel: string; label: string; enrolledLabel: string }>;
}

/** Provenance of an account's newest observation. */
export interface ProvenanceModel {
  source: string;
  /** `3m ago`. */
  age: string;
  /**
   * The newest observation's freshness. A held reading is never stale (spec
   * § Staleness and presumed resets), so it is badged `held`, not by its age.
   */
  freshness: WindowFreshness;
  /** The badge text: `fresh`, `stale`, `held`, `reset since`. */
  freshnessLabel: string;
  /** When the newest observation was made, as a friendly local time (`Thu 15:00`), for the hover text. */
  observedAt: string;
  deviceId: string;
}

/** An account's availability, ready to draw. */
export interface AvailabilityModel {
  state: 'now' | 'at' | 'unknown';
  /** `Available now`, `Available in 22m`, `Unknown (signed out)`. */
  label: string;
  tone: LimitTone;
  stale: boolean;
}

/** One account card. Built only from whitelisted fields (AL-AREQ6). */
export interface AccountCardModel {
  accountId: string;
  name: string;
  agent: string;
  provider: string;
  providerLabel: string;
  /** The dense table's provider icon (AL44), named by `providerLabel`. */
  providerMark: ProviderMarkModel;
  planTier: string | null;
  /** The Claude plan line, `Claude · Ultra` (AL48; {@link planLabel}), or `null`. */
  planLabel: string | null;
  /** The plan as the subscription model reads it (AL31), or `null`. */
  subscription: SubscriptionModel | null;
  availability: AvailabilityModel;
  /** The provider exposes no limits: a state, not an error. */
  noLimitSource: boolean;
  /** No window observed yet, for a provider that does have a source. */
  noObservations: boolean;
  /**
   * The account's credentials at a glance, from the server's
   * `credential_summary` (AL4b), in the CLI's words; `null` from a server
   * that predates it.
   */
  credentialSummary: CredentialSummaryModel | null;
  /** Every window but the banked-reset row, which is a count, not a meter. */
  meters: WindowMeterModel[];
  /**
   * The account's bankable rate-limit resets (AL27), one form for Codex
   * (its banked count) and Claude (usable now, or the next availability):
   * the field the AL-WEBUI-DENSE "Bankable resets" column renders, as its
   * `label` (`3 banked`, `1 available`, `next: 18:00`). 0 is a reading;
   * `null` when there is no reading: `bankableSupported` says whether that
   * is "no such feature" or "not observed yet".
   */
  bankableResets: BankedResetsModel | null;
  /**
   * Whether the account has bankable resets: it has a reading, or its
   * provider has the feature ({@link providerHasBankableResets}). With
   * `bankableResets` `null`, `true` means "no reset count observed yet" and
   * `false` "this provider reports no bankable resets".
   */
  bankableSupported: boolean;
  /**
   * The dense row's 5-hour bar (AL28), from the account-wide window; `null`
   * without one, and always for an account with no 5-hour limit (AL48).
   */
  fiveHour: LimitBarModel | null;
  /**
   * AL48: the 5h cell's "No 5h cap" for an account whose 5-hour limit is
   * absent, drawn in place of the bar; `null` for every other account.
   */
  noFiveHourCap: NoFiveHourCapModel | null;
  /** The row detail's line on the 5-hour limit ({@link fiveHourLimitNote}), or `null`. */
  fiveHourLimitNote: string | null;
  /** The dense row's weekly bar (AL28), from the account-wide window; `null` without one. */
  weekly: LimitBarModel | null;
  /** The 5-hour underutilization score and its inputs (AL28), at the render time. */
  pacing: PacingModel;
  /** {@link pacingLabel} of `pacing`. */
  pacingLabel: string;
  /** The weekly reset and the unspent share (MAS-AREQ7). */
  expiry: ExpiryModel;
  provenance: ProvenanceModel | null;
  /** The newest device's facts, shown expanded. */
  credential: CredentialDeviceModel | null;
  /** Every other device's facts, collapsed behind "N devices". */
  otherDevices: CredentialDeviceModel[];
  /** Collector problems: `Backoff until 14:20 (provider throttled)`. */
  collectorNotes: string[];
  /** What the user should do about the account (AL30), or `null`. */
  guidance: AccountGuidanceModel | null;
  /**
   * A refresh in flight (AL25): `Refreshing… (started 12s ago)`; `null` when
   * none runs. The stored reading stays on the card meanwhile.
   */
  refreshing: string | null;
  /**
   * The account's last refresh (AL26): which path served it and what the
   * paths before it answered; `null` until a refresh ran in this daemon (and
   * always from a server).
   */
  lastRefresh: RefreshRecordModel | null;
  /**
   * The account's most recent refresh that fell back (AL26), when it is not
   * the last refresh itself; `null` otherwise.
   */
  lastFallback: RefreshRecordModel | null;
  /**
   * How a setup-token account is kept current (AL25): by a bounded one-token
   * probe, where an OAuth login would be refreshed for free; `null` for any
   * other credential.
   */
  refreshNote: string | null;
  /**
   * The Refresh button and its outcome (AL11b); `null` for an account with no
   * limit source, which no refresh can read.
   */
  refresh: RefreshButtonModel | null;
  /**
   * The row's word on a manual refresh (AL44, "Refresh all, per row"):
   * `queued` while an accepted account waits for its turn, or the short
   * reason it was not refreshed (`no refresh path`); `null` otherwise, and
   * once a newer reading arrived.
   */
  rowRefreshNote: RowRefreshNoteModel | null;
}

/** One provider group of cards. */
export interface ProviderGroupModel {
  provider: string;
  label: string;
  cards: AccountCardModel[];
}

/** The whole page. */
export interface DashboardModel {
  /** One group per provider in `provider` mode; one unnamed group (`all`) in every other order. */
  groups: ProviderGroupModel[];
  /** Accounts before filtering, for the "N of M" line and the empty states. */
  totalAccounts: number;
  shownAccounts: number;
  providers: Array<{ provider: string; label: string }>;
  /** Where the accounts come from (AL41): the hub's view, or a local copy as a warning banner. */
  viewLine: ViewLineModel;
  /**
   * Why the table has no rows, said in its body under the column headers
   * (spec § WebUI dashboard, "One adaptive layout"): the list is being read,
   * could not be read, holds no account, or no account matches the filters.
   * `null` while there are rows to show. The table and its headers are drawn
   * in every case; only this placeholder takes the rows' place.
   */
  placeholder: TablePlaceholderModel | null;
  /**
   * The second header line (AL16, narrowed by AL41). Under a `view`, only
   * when this device's own readings are not reaching the hub
   * ({@link toPushLine}); from a daemon older than AL40, which sends no
   * `view`, the AL16 sync line ({@link toSyncLine}). `null` when there is
   * nothing to say.
   */
  syncLine: SyncLineModel | null;
}

/**
 * Why the dense table has no rows (spec § WebUI dashboard, "One adaptive
 * layout"): `loading` before the first list arrives, `unavailable` when the
 * first read failed (the page keeps trying), `empty` for a list without
 * accounts, `filtered` when the filters hide every account.
 */
export type TablePlaceholderKind = 'loading' | 'unavailable' | 'empty' | 'filtered';

/** The table body's placeholder: one full-width row in place of the accounts. */
export interface TablePlaceholderModel {
  kind: TablePlaceholderKind;
  title: string;
  /** A second, quieter line saying what to do or what happens next; `null` for none. */
  hint: string | null;
}

/** The placeholder of `kind` (a fresh copy, in the interface language). */
export function tablePlaceholder(kind: TablePlaceholderKind): TablePlaceholderModel {
  switch (kind) {
    case 'loading':
      return { kind, title: format(t`Loading account limits…`), hint: null };
    case 'unavailable':
      return {
        kind,
        title: format(t`No account limits to show yet`),
        hint: format(t`The list could not be read; the page keeps trying.`),
      };
    case 'empty':
      return {
        kind,
        title: format(t`No accounts yet`),
        hint: format(t`Add an agent account on the Credentials page to see its limits here.`),
      };
    case 'filtered':
      return { kind, title: format(t`No account matches these filters.`), hint: null };
  }
}

/**
 * The page before it has a list to show (spec § WebUI dashboard, "One
 * adaptive layout"): the same dashboard, toolbar, view line region and
 * table headers as with accounts, its table body the `loading` or
 * `unavailable` placeholder. There is no `view` yet, so the view line is
 * a quiet, empty line (origin `pending`): saying "local copy" before the
 * daemon has answered would be a guess. The region is still drawn, so the
 * first answer's line is announced in place.
 */
export function toPendingDashboardModel(phase: 'loading' | 'unavailable'): DashboardModel {
  return {
    groups: [],
    totalAccounts: 0,
    shownAccounts: 0,
    providers: [],
    viewLine: { origin: 'pending', tone: 'info', banner: false, text: '' },
    placeholder: tablePlaceholder(phase),
    syncLine: null,
  };
}

/** Options of {@link toAccountCardModel} and {@link toDashboardModel}. */
export interface RenderOptions {
  clock?: ClockFormat;
  /** Each account's manual refresh, as the page tracks it (AL11b). */
  refreshStates?: RefreshStates;
  /** The daemon's server synchronization (AL16). */
  syncStatus?: AccountLimitsSyncStatus;
  /** Where the accounts come from (AL41); absent from a daemon older than AL40. */
  view?: AccountLimitsView;
  /** How the page receives updates, for the hub's view line (AL41). */
  live?: AccountLimitsLiveMode;
}

const WINDOW_KIND_ORDER = [
  'rolling_5h',
  'weekly',
  'daily',
  'monthly',
  'per_minute',
  'overage',
  'other',
  'credits',
];

function windowOrder(window: AccountLimitWindow): number {
  const index = WINDOW_KIND_ORDER.indexOf(window.window_kind);
  return index < 0 ? WINDOW_KIND_ORDER.length : index;
}

/** The account's windows in display order: 5-hour, weekly, …; account-wide before scoped. */
export function orderWindows(windows: AccountLimitWindow[]): AccountLimitWindow[] {
  return windows.slice().sort((a, b) => {
    const kind = windowOrder(a) - windowOrder(b);
    if (kind !== 0) return kind;
    return a.scope < b.scope ? -1 : a.scope > b.scope ? 1 : 0;
  });
}

/** Build the drawable model of one window at `nowMs`. */
export function toWindowMeterModel(
  window: AccountLimitWindow,
  nowMs: number,
  options: RenderOptions = {},
): WindowMeterModel {
  const freshness = windowFreshnessAt(window, nowMs);
  const rolledOver = freshness === 'rolled_over';
  const balance = isBalanceWindow(window);
  const used = windowUsedPercentAt(window, nowMs);
  const reset = window.reset_at_ms;
  const resetClock = reset === null ? null : formatClockTime(reset, nowMs, options.clock);

  let resetLabel: string | null = null;
  if (reset !== null && resetClock !== null) {
    if (rolledOver) {
      resetLabel = format(
        t({
          comment: 'resetClock: a local clock time such as "14:05"',
        })`reset ${resetClock} — not observed since`,
      );
    } else if (freshness === 'held') {
      const countdown = formatResetCountdown(reset - nowMs);
      resetLabel = format(
        t({
          comment:
            'resetClock: a local clock time such as "14:05"; countdown: the time left, e.g. "22m 05s"',
        })`limited until ${resetClock} (in ${countdown})`,
      );
    } else if (reset > nowMs) {
      const countdown = formatResetCountdown(reset - nowMs);
      resetLabel = format(
        t({
          comment: 'countdown: the time left, e.g. "1h 12m" or "3d 04h"',
        })`resets in ${countdown}`,
      );
    }
  }

  // AL51: a rolled-over window shows no share, not the presumed 0 %.
  let percentLabel = '—';
  if (rolledOver) percentLabel = '';
  else if (used !== null) percentLabel = percentText(used);

  // An overage the provider rejected: extra usage is not available, which
  // is no limit to wait for (AL-INVALID-FIX).
  if (!rolledOver && isExtraUsageUnavailable(window)) {
    return {
      key: `${window.window_kind}:${window.scope}`,
      label: windowLabel(window),
      display: 'meter',
      freshness,
      tone: 'unknown',
      barPercent: null,
      percentLabel: format(t({ ctx: 'extra usage' })`not available`),
      usedLabel: null,
      balanceLabel: null,
      resetLabel: null,
      resetClock: null,
    };
  }

  let usedLabel: string | null = null;
  if (!balance && !rolledOver && window.used !== null && window.limit_value !== null) {
    const unit = window.unit ? ` ${window.unit}` : '';
    usedLabel = `${formatNumber(window.used)} / ${formatNumber(window.limit_value)}${unit}`;
  }

  let display: WindowMeterModel['display'] = 'meter';
  if (balance) display = 'balance';
  else if (rolledOver) display = 'reset';
  return {
    key: `${window.window_kind}:${window.scope}`,
    label: windowLabel(window),
    display,
    freshness,
    tone: balance ? 'ok' : statusTone(windowStatusAt(window, nowMs)),
    barPercent: display !== 'meter' || used === null ? null : Math.min(100, Math.max(0, used)),
    percentLabel: balance ? '' : percentLabel,
    usedLabel,
    balanceLabel: balance ? formatBalance(window) : null,
    resetLabel: balance ? null : resetLabel,
    resetClock: balance ? null : resetClock,
  };
}

/**
 * How a window's use compares with its ideal burn (AL28): `under` when the
 * used share is at or left of the marker, `over` right of it, `depleted` for
 * a depleted window (drawn full), `unknown` without a share or a marker.
 */
export type PaceTone = 'under' | 'over' | 'depleted' | 'unknown';

/**
 * One limit bar of the dense table's row (AL28, AL-WEBUI-DENSE): the used
 * share with the ideal-burn marker at the elapsed share of the window, and
 * the compact time to its reset.
 *
 * AL51 (Open Question 23, Option B): a window whose reset passed since it
 * was last read is a reset-only cell, `kind` `reset`: its {@link
 * rolledOverCellLabel} (`reset at 14:05`) and nothing else, so `percent`,
 * `percentLabel`, `expectedPercent` and `eta` are `null`. Its presumed 0 %
 * still decides the availability and the orders ({@link availabilityAt},
 * {@link pacingOf}, {@link compareAccounts}).
 */
export interface LimitBarModel {
  /** `bar`: the meter; `reset`: a rolled-over window, its reset time only (AL51). */
  kind: 'bar' | 'reset';
  /** `rolling_5h` or `weekly`. */
  key: 'rolling_5h' | 'weekly';
  /** `5h`, `Weekly`. */
  label: string;
  /** Bar width 0-100 (clamped); 100 for a depleted window; `null` with no share or `reset`. */
  percent: number | null;
  /**
   * `42%`, `—`: the share in words for the meter's value and hover text;
   * `null` for a `reset` cell. AL44: the table prints no percentage beside
   * the bar.
   */
  percentLabel: string | null;
  /** The cell's text of a `reset` cell, `reset at 14:05`; `null` for a bar. */
  resetLabel: string | null;
  /** The ideal-burn marker's position, 0-100: `elapsed / length × 100`; `null` when unknown. */
  expectedPercent: number | null;
  pace: PaceTone;
  /** The window's status tone, as the detail's meter shows it. */
  tone: LimitTone;
  /** Compact time to the reset (`2h14m`), when one is ahead. */
  resetIn: string | null;
  /** The reset as a clock time (`14:05`, `Oct 23, 09:00`), for the hover text. */
  resetAt: string | null;
  /**
   * The bar in words, for assistive technology and the hover text; for a
   * `reset` cell, `5h limit reset at 14:05; not read since`.
   */
  description: string;
  /** The window's ETA to its limit (AL44), shown under the bar; `null` for a `reset` cell. */
  eta: LimitEtaModel | null;
}

/**
 * The cell of a rolled-over window (AL51): `reset at 14:05`, the reset as a
 * friendly clock time ({@link formatClockTime}); `reset since` when a server
 * said `rolled_over` without a reset time. The terminal surfaces say the
 * same (`ah_account_limits_hub::dense::rolled_over_cell`).
 */
export function rolledOverCellLabel(resetClock: string | null): string {
  return resetClock === null
    ? resetSinceLabel()
    : format(
        t({ comment: 'resetClock: a local clock time such as "14:05"' })`reset at ${resetClock}`,
      );
}

/**
 * The accessible name and hover text of a rolled-over window's cell (AL51):
 * `5h limit reset at 14:05; not read since`.
 */
export function rolledOverDescription(label: string, resetClock: string | null): string {
  return resetClock === null
    ? format(
        t({
          comment: 'label: the window\'s name, e.g. "5h" or "Weekly"',
        })`${label} limit reset since; not read since`,
      )
    : format(
        t({
          comment:
            'label: the window\'s name, e.g. "5h" or "Weekly"; resetClock: a local clock time such as "14:05"',
        })`${label} limit reset at ${resetClock}; not read since`,
      );
}

/**
 * A window's ETA to its limit, ready to draw (AL44): the compact phrase
 * under the bar and its hover text.
 */
export interface LimitEtaModel {
  state: LimitEtaState;
  /** `limit in ~1h40m`, `ok until reset`, `limited`, `idle`; `null` for `unknown`. */
  label: string | null;
  /** The sentence with the friendly absolute time; `null` for `unknown`. */
  title: string | null;
}

/**
 * The ETA of `window` (labelled `label`, `5h` or `Weekly`) at `nowMs`, in
 * the table's words: `limit in ~1h40m` with the time on hover, `ok until
 * reset`, `limited`, `idle`, or nothing when unknown.
 */
export function toLimitEtaModel(
  window: AccountLimitWindow,
  label: string,
  nowMs: number,
  clock: ClockFormat = {},
): LimitEtaModel {
  const eta = limitEtaOf(window, nowMs);
  const resetAt =
    window.reset_at_ms === null ? null : formatClockTime(window.reset_at_ms, nowMs, clock);
  switch (eta.state) {
    case 'exhausts_at': {
      const atMs = eta.atMs ?? nowMs;
      const duration = formatCompactDuration(atMs - nowMs);
      const at = formatClockTime(atMs, nowMs, clock);
      return {
        state: eta.state,
        label: format(
          t({ comment: 'duration: a compact time, e.g. "1h40m"' })`limit in ~${duration}`,
        ),
        title:
          resetAt === null
            ? format(
                t({
                  comment:
                    'label: the window, e.g. "5h" or "weekly"; at: a local clock time such as "14:05"',
                })`At this rate the ${label} limit is reached at ${at}`,
              )
            : format(
                t({
                  comment:
                    'label: the window, e.g. "5h" or "weekly"; at, resetAt: local clock times such as "14:05"',
                })`At this rate the ${label} limit is reached at ${at}, before it resets at ${resetAt}`,
              ),
      };
    }
    case 'not_before_reset':
      return {
        state: eta.state,
        label: format(t`ok until reset`),
        title:
          resetAt === null
            ? format(
                t({
                  comment: 'label: the window, e.g. "5h" or "weekly"',
                })`At this rate the ${label} window resets before its limit is reached`,
              )
            : format(
                t({
                  comment:
                    'label: the window, e.g. "5h" or "weekly"; resetAt: a local clock time such as "14:05"',
                })`At this rate the ${label} window resets at ${resetAt} before its limit is reached`,
              ),
      };
    case 'limited': {
      if (eta.atMs === null) {
        return {
          state: eta.state,
          label: limitedWord(),
          title: format(
            t({
              comment: 'label: the window, e.g. "5h" or "weekly"',
            })`The ${label} limit is reached; the reset time is not known`,
          ),
        };
      }
      const until = formatClockTime(eta.atMs, nowMs, clock);
      return {
        state: eta.state,
        label: limitedWord(),
        title: format(
          t({
            comment:
              'label: the window, e.g. "5h" or "weekly"; until: a local clock time such as "14:05"',
          })`The ${label} limit is reached until ${until}`,
        ),
      };
    }
    case 'idle':
      return {
        state: eta.state,
        label: format(t({ ctx: 'limit state' })`idle`),
        title: format(
          t({
            comment: 'label: the window, e.g. "5h" or "weekly"',
          })`Nothing used in this ${label} window yet`,
        ),
      };
    default:
      return { state: eta.state, label: null, title: null };
  }
}

/** A bar's pace in words, for its description. */
function paceWords(pace: PaceTone): string {
  switch (pace) {
    case 'under':
      return format(t`under ideal burn`);
    case 'over':
      return format(t`over ideal burn`);
    case 'depleted':
      return format(t({ ctx: 'limit state' })`depleted`);
    case 'unknown':
      return format(t`pace unknown`);
  }
}

/** Build the dense row's bar of the account-wide window of `kind` at `nowMs`, or `null`. */
export function toLimitBarModel(
  windows: AccountLimitWindow[],
  kind: 'rolling_5h' | 'weekly',
  nowMs: number,
  options: RenderOptions = {},
): LimitBarModel | null {
  const window = accountWideWindow(windows, kind);
  if (!window) return null;
  const label =
    kind === 'rolling_5h'
      ? format(t({ ctx: 'limit window' })`5h`)
      : format(t({ ctx: 'limit window' })`Weekly`);
  const reset = window.reset_at_ms;
  const resetAt = reset === null ? null : formatClockTime(reset, nowMs, options.clock);
  if (windowFreshnessAt(window, nowMs) === 'rolled_over') {
    // AL51: the reset time only; no share, bar, marker or ETA.
    return {
      kind: 'reset',
      key: kind,
      label,
      percent: null,
      percentLabel: null,
      resetLabel: rolledOverCellLabel(resetAt),
      expectedPercent: null,
      pace: 'unknown',
      tone: 'unknown',
      resetIn: null,
      resetAt,
      description: rolledOverDescription(label, resetAt),
      eta: null,
    };
  }
  const used = windowUsedPercentAt(window, nowMs);
  const depleted = isWindowDepletedAt(window, nowMs);
  const expected = expectedFractionAt(window, nowMs);
  const expectedPercent = expected === null ? null : expected * 100;
  let pace: PaceTone = 'unknown';
  if (depleted) pace = 'depleted';
  else if (used !== null && expectedPercent !== null) {
    pace = used <= expectedPercent ? 'under' : 'over';
  }
  const percent = depleted ? 100 : used === null ? null : Math.min(100, Math.max(0, used));
  let percentLabel = '—';
  if (used !== null) percentLabel = percentText(used);
  else if (depleted) percentLabel = limitedWord();
  const resetAhead = reset !== null && reset > nowMs;
  const paceText = paceWords(pace);
  let description: string;
  if (expectedPercent === null) {
    description = format(
      t({
        comment:
          'label: the window, e.g. "5h" or "Weekly"; percentLabel: the used share, e.g. "42%"; paceText: e.g. "under ideal burn"',
      })`${label} limit ${percentLabel} used (${paceText})`,
    );
  } else {
    const ideal = percentText(expectedPercent);
    description = format(
      t({
        comment:
          'label: the window, e.g. "5h" or "Weekly"; percentLabel, ideal: shares such as "42%"; paceText: e.g. "under ideal burn"',
      })`${label} limit ${percentLabel} used, ideal burn ${ideal} by now (${paceText})`,
    );
  }
  // The window's name inside the ETA's sentences.
  const etaLabel =
    kind === 'rolling_5h'
      ? format(t({ ctx: 'limit window inside a sentence' })`5h`)
      : format(t({ ctx: 'limit window inside a sentence' })`weekly`);
  return {
    kind: 'bar',
    key: kind,
    label,
    percent,
    percentLabel,
    resetLabel: null,
    expectedPercent,
    pace,
    tone: statusTone(windowStatusAt(window, nowMs)),
    resetIn: resetAhead ? formatCompactDuration(reset - nowMs) : null,
    resetAt,
    description,
    eta: toLimitEtaModel(window, etaLabel, nowMs, options.clock),
  };
}

/**
 * The pacing in words for the row's detail: `0.40× ideal pace`,
 * `depleted (weekly)`; AL48: `0.40× ideal pace (weekly)` when the weekly
 * window binds alone.
 */
export function pacingLabel(pacing: PacingModel): string {
  const weeklyBasis = pacing.basis === 'weekly';
  switch (pacing.state) {
    case 'paced': {
      const score = (pacing.score ?? 0).toFixed(2);
      return weeklyBasis
        ? format(
            t({
              comment: 'score: a number with two decimals, e.g. "0.40"',
            })`${score}× ideal pace (weekly)`,
          )
        : format(
            t({ comment: 'score: a number with two decimals, e.g. "0.40"' })`${score}× ideal pace`,
          );
    }
    case 'depleted':
      return pacing.depletedWindow === 'weekly'
        ? format(t`depleted (weekly)`)
        : format(t`depleted (5h)`);
    default:
      return weeklyBasis
        ? format(t`unknown (no weekly reading)`)
        : format(t`unknown (no 5h reading)`);
  }
}

/** The 5h cell's text for an account with no 5-hour limit (AL48), in English. */
export const NO_FIVE_HOUR_CAP_LABEL = 'No 5h cap';

/** Its accessible name and hover sentence (AL48), in English. */
export const NO_FIVE_HOUR_CAP_TITLE =
  'No 5-hour limit: verified account; the weekly limit is the only one';

/** {@link NO_FIVE_HOUR_CAP_LABEL} and {@link NO_FIVE_HOUR_CAP_TITLE} in the interface language. */
function noFiveHourCap(): NoFiveHourCapModel {
  return {
    label: format(t`No 5h cap`),
    title: format(t`No 5-hour limit: verified account; the weekly limit is the only one`),
  };
}

/** The 5h cell of an account with no 5-hour limit, in place of the bar (AL48). */
export interface NoFiveHourCapModel {
  /** {@link NO_FIVE_HOUR_CAP_LABEL}. */
  label: string;
  /** {@link NO_FIVE_HOUR_CAP_TITLE}. */
  title: string;
}

/** The words of an {@link AccountFiveHourLimit} evidence signal; `other signal` for one this version does not know. */
function fiveHourSignalLabel(signal: string): string {
  switch (signal) {
    case 'usage_api':
      return format(t`usage API`);
    case 'usage_page':
      return format(t`usage page`);
    case 'window':
      return format(t`5-hour reading`);
    default:
      return format(t`other signal`);
  }
}

/**
 * The row detail's line on the 5-hour limit (AL48), worded as the terminal
 * surfaces word it (`ah_account_limits_hub::dense::five_hour_limit_detail`):
 * `Verified: no 5-hour limit (usage API, 12m ago)` when it is absent and
 * served verified, `5-hour limit: none (…)` when absent but not served
 * verified, `5-hour limit: signals disagree` when the two signals disagree
 * (the 5-hour bar is shown as before); `null` otherwise, where the bar says
 * all there is. A signal this version does not know reads `other signal`,
 * so a served free-text value is never shown.
 */
export function fiveHourLimitNote(
  limit: AccountFiveHourLimit | null | undefined,
  nowMs: number,
): string | null {
  if (!limit) return null;
  if (isFiveHourLimitAbsent(limit)) {
    const evidence = limit.evidence;
    const verified = limit.verified === true;
    if (!evidence) {
      return verified ? format(t`Verified: no 5-hour limit`) : format(t`5-hour limit: none`);
    }
    const signal = fiveHourSignalLabel(evidence.signal);
    const age = formatAge(Math.max(0, nowMs - evidence.observed_at_ms));
    return verified
      ? format(
          t({
            comment:
              'signal: where it was read, e.g. "usage API"; age: how long ago, e.g. "12m ago"',
          })`Verified: no 5-hour limit (${signal}, ${age})`,
        )
      : format(
          t({
            comment:
              'signal: where it was read, e.g. "usage API"; age: how long ago, e.g. "12m ago"',
          })`5-hour limit: none (${signal}, ${age})`,
        );
  }
  if (limit.state === 'unknown' && limit.reason === 'signals_disagree') {
    return format(t`5-hour limit: signals disagree`);
  }
  return null;
}

/**
 * The Account cell's plan line from the served Claude `plan` (AL48):
 * `Claude · Ultra`, `Claude · Max or Ultra` for a bare `max`; `null` when no
 * plan is served (another provider, or a server that predates AL48) or it
 * names none, where the row falls back to the raw `plan_tier`.
 */
export function planLabel(plan: AccountPlan | null | undefined): string | null {
  return plan?.label ? `Claude · ${plan.label}` : null;
}

/** The provenance badge of a freshness. */
function freshnessLabel(freshness: WindowFreshness): string {
  switch (freshness) {
    case 'fresh':
      return format(t({ ctx: 'freshness' })`fresh`);
    case 'stale':
      return staleWord();
    case 'held':
      return format(t({ ctx: 'freshness' })`held`);
    case 'rolled_over':
      return resetSinceLabel();
  }
}

/** Why an account's availability is unknown, in words; `null` for a reason this version does not know. */
function unknownReasonLabel(reason: string): string | null {
  switch (reason) {
    case 'signed_out':
      return signedOutWord();
    case 'invalid':
      return credentialRefusedWord();
    case 'no_source':
      return format(t`no observations yet`);
    case 'limited_reset_unknown':
      return format(t`limited, reset time not reported`);
    case 'stale':
      return staleWord();
    default:
      return null;
  }
}

/** Build the drawable availability of `account` at `nowMs`. */
export function toAvailabilityModel(account: AccountLimits, nowMs: number): AvailabilityModel {
  return availabilityModelOf(account.availability, account.no_limit_source, nowMs);
}

/**
 * The drawable form of a served `availability` at `nowMs` (see
 * {@link availabilityAt}); `noLimitSource` names a provider with no limit
 * source rather than a missing reading.
 */
function availabilityModelOf(
  served: AccountAvailability,
  noLimitSource: boolean,
  nowMs: number,
): AvailabilityModel {
  const availability = servedAvailabilityAt(served, nowMs);
  if (availability.state === 'now') {
    return {
      state: 'now',
      label: availability.stale ? format(t`Available now (stale)`) : format(t`Available now`),
      tone: availability.stale ? 'unknown' : 'ok',
      stale: availability.stale,
    };
  }
  if (availability.state === 'at' && availability.available_at_ms !== null) {
    const countdown = formatResetCountdown(availability.available_at_ms - nowMs);
    return {
      state: 'at',
      label: format(
        t({
          comment: 'countdown: the time left, e.g. "22m 05s" or "3d 04h"',
        })`Available in ${countdown}`,
      ),
      tone: 'limited',
      stale: false,
    };
  }
  // A provider with a readable source that has not been observed yet has
  // no data yet, which is not "unknown" (AL4b; the CLI's "no data yet").
  if (!noLimitSource && availability.reason === 'no_source') {
    return {
      state: 'unknown',
      label: format(t`No data yet`),
      tone: 'unknown',
      stale: availability.stale,
    };
  }
  // A reason this version does not know is the server's code, shown as is.
  const reason =
    noLimitSource && availability.reason === 'no_source'
      ? format(t`no limit source`)
      : (unknownReasonLabel(availability.reason ?? '') ??
        availability.reason ??
        format(t({ ctx: 'availability reason' })`unknown`));
  return {
    state: 'unknown',
    label: format(
      t({
        comment:
          'reason: why the availability is unknown, e.g. "signed out", or a code the server sent',
      })`Unknown (${reason})`,
    ),
    tone: availability.reason === 'limited_reset_unknown' ? 'limited' : 'unknown',
    stale: availability.stale,
  };
}

/** A device's sign-in state in words; an unknown state is shown as is. */
function signedInLabel(signedIn: string): string {
  switch (signedIn) {
    case 'signed_in':
      return format(t`Signed in`);
    case 'signed_out':
      return format(t`Signed out`);
    case 'invalid':
      return format(t`Credential refused`);
    case 'unknown':
      return format(t`Sign-in state unknown`);
    default:
      return signedIn;
  }
}

/**
 * The coarse label of a stored `credential_kind`, in the words of the
 * server's `credential_summary` labels (AL4b) so the card and the CLI agree.
 * The summary's own label, which also tells a Claude setup token and a
 * Google OAuth login apart, wins for the device it describes.
 */
function storedCredentialKindLabel(kind: string): string {
  switch (kind) {
    case 'static-key':
      return format(t`API key`);
    case 'long-lived-issued-token':
      return format(t`Long-lived token`);
    case 'rotating-token':
      // A protocol's name.
      return 'OAuth';
    case 'browser-session':
      return browserSessionLabel();
    default:
      return kind;
  }
}

/**
 * How far ahead a credential expiry is still counted down: 365 days, as in
 * the CLI (`COUNTDOWN_HORIZON_MS` in `crates/ah-cli/src/credentials/status.rs`;
 * `specs/Account-Limits-Dashboard.md` § CLI). A Claude setup token lasts one
 * year and a browser cookie at most 400 days (RFC 6265bis § 5.6.1), so
 * beyond it the card says "in >1y"; an OAuth access token (hours to days in
 * practice) expiring beyond it is called implausible: a placeholder or a
 * timestamp in the wrong unit, not a 73-year countdown.
 */
export const COUNTDOWN_HORIZON_MS = 365 * 24 * 60 * 60 * 1000;

/** The credential summary of a card, ready to draw (AL4b). */
export interface CredentialSummaryModel {
  /** `Setup token`, `OAuth`, `API key`, `Browser session`; `null` with no kind. */
  agentLabel: string | null;
  /** `session 9d`, `session >1y`, `session expired`, `session`, or `none`. */
  softLabel: string;
  /** `TOTP + passkey`, or `none enrolled`. */
  hardLabel: string;
}

/** `setup token` → `Setup token`; `OAuth` and `API key` stay as they are. */
function sentenceCase(label: string): string {
  return label.charAt(0).toUpperCase() + label.slice(1);
}

/** A hard factor's kind in a word; an unknown kind is shown as is. */
function factorKindShortLabel(kind: string): string {
  switch (kind) {
    case 'totp':
      return 'TOTP';
    case 'passkey':
      return format(t`passkey`);
    case 'email':
      return format(t({ ctx: 'sign-in factor' })`email`);
    default:
      return kind;
  }
}

/**
 * A soft credential's time left, as `formatExpiry` rounds it (down to one
 * unit, as the CLI's badge does): `session 9d`, `session 3h`, `session <1m`.
 * `atMs` is ahead of `nowMs`.
 */
function sessionLeftLabel(atMs: number, nowMs: number): string {
  const totalMinutes = Math.floor((atMs - nowMs) / MINUTE_MS);
  if (totalMinutes < 1) return format(t`session <1m`);
  if (totalMinutes < 60) {
    const minutes = String(totalMinutes);
    return format(
      t({ comment: 'minutes: whole minutes left; m abbreviates minutes' })`session ${minutes}m`,
    );
  }
  const totalHours = Math.floor(totalMinutes / 60);
  if (totalHours < 24) {
    const hours = String(totalHours);
    return format(
      t({ comment: 'hours: whole hours left; h abbreviates hours' })`session ${hours}h`,
    );
  }
  const days = String(Math.floor(totalHours / 24));
  return format(t({ comment: 'days: whole days left; d abbreviates days' })`session ${days}d`);
}

/**
 * The drawable form of a server's `credential_summary` at `nowMs`: the CLI's
 * SOFT/HARD badge in words (`Soft: session 9d · Hard: TOTP + passkey`).
 */
export function toCredentialSummaryModel(
  summary: AccountCredentialSummary,
  nowMs: number,
): CredentialSummaryModel {
  let softLabel = format(t({ ctx: 'soft credential' })`none`);
  if (summary.soft.present) {
    const at = summary.soft.expires_at_ms;
    if (at === null) {
      softLabel = format(t({ ctx: 'soft credential' })`session`);
    } else if (at <= nowMs) {
      softLabel = format(t`session expired`);
    } else if (at - nowMs > COUNTDOWN_HORIZON_MS) {
      softLabel = format(t`session >1y`);
    } else {
      softLabel = sessionLeftLabel(at, nowMs);
    }
  }
  const kinds = summary.hard.factor_kinds.map(factorKindShortLabel);
  return {
    // The server's own label, shown as it words it.
    agentLabel:
      summary.agent_credential.label === null ? null : sentenceCase(summary.agent_credential.label),
    softLabel,
    hardLabel: kinds.length === 0 ? format(t`none enrolled`) : kinds.join(' + '),
  };
}

function expiryRow(
  kind: ExpiryRowModel['kind'],
  label: string,
  atMs: number,
  nowMs: number,
  clock: ClockFormat,
): ExpiryRowModel {
  // The friendly local time of the expiry, for the hover text (AL44: no raw
  // timestamp on the page).
  const at = formatClockTime(atMs, nowMs, clock);
  // Past the countdown horizon the time left is not counted in days, and an
  // access token that far ahead is implausible (`COUNTDOWN_HORIZON_MS`).
  if (atMs - nowMs > COUNTDOWN_HORIZON_MS) {
    const date = formatFriendlyDate(atMs, nowMs, clock);
    return kind === 'access'
      ? {
          kind,
          label,
          value: format(
            t({ comment: 'date: a friendly date such as "Oct 21, 2099"' })`Implausible (${date})`,
          ),
          severity: 'warn',
          at,
        }
      : { kind, label, value: format(t`in >1y`), severity: 'ok', at };
  }
  // `credentials-vm.ts` takes ISO timestamps and an injectable `now`; the
  // dashboard reuses its formatting and severity rather than a second rule.
  // The ISO string is that function's input only, never shown.
  const iso = new Date(atMs).toISOString();
  const now = new Date(nowMs);
  return { kind, label, value: formatExpiry(iso, now), severity: expirySeverity(iso, now), at };
}

/**
 * Build the drawable facts of one device at `nowMs`. `summaryLabel` is the
 * server summary's label of this device's credential (AL4b), which names it
 * more precisely than the stored kind alone.
 */
export function toCredentialDeviceModel(
  facts: AccountCredentialFacts,
  nowMs: number,
  summaryLabel: string | null = null,
  clock: ClockFormat = {},
): CredentialDeviceModel {
  const expiries: ExpiryRowModel[] = [];
  if (facts.access_expires_at_ms !== null) {
    expiries.push(
      expiryRow('access', format(t`Access token`), facts.access_expires_at_ms, nowMs, clock),
    );
  }
  const refreshTokenLabel = format(t`Refresh token`);
  if (facts.refresh_expires_at_ms !== null) {
    expiries.push(
      expiryRow('refresh', refreshTokenLabel, facts.refresh_expires_at_ms, nowMs, clock),
    );
  } else if (facts.credential_kind === 'rotating-token') {
    // Spec: NULL refresh expiry "is shown as 'not stated'".
    expiries.push({
      kind: 'refresh',
      label: refreshTokenLabel,
      value: format(t({ ctx: 'expiry' })`not stated`),
      severity: 'ok',
      at: null,
    });
  }
  if (facts.issued_token_expires_at_ms !== null) {
    expiries.push(
      expiryRow(
        'issued_token',
        format(t`Issued token`),
        facts.issued_token_expires_at_ms,
        nowMs,
        clock,
      ),
    );
  }
  if (facts.session_expires_at_ms !== null) {
    expiries.push(
      expiryRow('session', browserSessionLabel(), facts.session_expires_at_ms, nowMs, clock),
    );
  }
  return {
    deviceId: facts.device_id,
    signedIn: facts.signed_in,
    signedInLabel: signedInLabel(facts.signed_in),
    kindLabel:
      summaryLabel !== null
        ? sentenceCase(summaryLabel)
        : facts.credential_kind === null
          ? null
          : storedCredentialKindLabel(facts.credential_kind),
    planTier: facts.plan_tier,
    lastVerifiedLabel:
      facts.last_verified_at_ms === null
        ? null
        : `${formatAge(Math.max(0, nowMs - facts.last_verified_at_ms))}${
            facts.last_verify_result ? ` (${facts.last_verify_result})` : ''
          }`,
    expiries,
    factors: facts.factors.map(factor => ({
      kindLabel: factorKindLabel(factor.kind),
      label: factor.label,
      enrolledLabel: formatFriendlyDate(factor.enrolled_at, nowMs, clock),
    })),
  };
}

/** A collector's outcome in words; an outcome this version does not know is shown as is. */
function collectorOutcomeLabel(outcome: string): string {
  switch (outcome) {
    case 'signed_out':
      return signedOutWord();
    case 'invalid':
      return credentialRefusedWord();
    case 'throttled':
      return format(t`provider throttled`);
    case 'drift':
      return format(t({ ctx: 'collector outcome' })`drift`);
    case 'unsupported':
      return format(t({ ctx: 'collector outcome' })`unsupported`);
    case 'error':
      return format(t({ ctx: 'collector outcome' })`error`);
    default:
      return outcome;
  }
}

/**
 * The note a collector's bookkeeping warrants, or `null` when it is fine:
 * `Backoff until 14:20 (provider throttled)` while backing off,
 * `Collector needs update (drift)` after a drifted response, and
 * `Collector: <outcome>` for any other failure.
 */
export function collectorNote(
  collector: AccountLimitCollector,
  nowMs: number,
  clock: ClockFormat = {},
): string | null {
  const outcome = collector.last_outcome;
  const reason = outcome ? collectorOutcomeLabel(outcome) : null;
  if (collector.backoff_until_ms !== null && collector.backoff_until_ms > nowMs) {
    const until = formatClockTime(collector.backoff_until_ms, nowMs, clock);
    return reason
      ? format(
          t({
            comment:
              'until: a local clock time such as "14:20"; reason: the collector\'s last outcome, e.g. "provider throttled"',
          })`Backoff until ${until} (${reason})`,
        )
      : format(t({ comment: 'until: a local clock time such as "14:20"' })`Backoff until ${until}`);
  }
  if (outcome === 'drift') return format(t`Collector needs update (drift)`);
  if (outcome && outcome !== 'ok') {
    return format(
      t({
        comment: 'reason: the collector\'s last outcome, e.g. "error" or "provider throttled"',
      })`Collector: ${reason}`,
    );
  }
  // AL23: a fallback whose last three or more exercises in a row disagreed
  // with the primary collector's reading.
  if (collector.disagrees_with) {
    const name = collector.collector;
    const other = collector.disagrees_with;
    return format(
      t({
        comment: 'name, other: collector identifiers, not translated',
      })`${name}: disagrees with ${other}`,
    );
  }
  return null;
}

/**
 * What a user should do about an account, shown on its row and dismissible
 * (spec § WebUI dashboard, "Upgrade and re-authentication guidance";
 * milestone AL30). It augments the row: the stored
 * readings stay as they are. At most one per account, the most urgent first.
 */
export interface AccountGuidanceModel {
  /**
   * `reauth`: the provider refused the credential (401/403, revoked,
   * expired); `update`: a collector's provider changed its answer's shape
   * (drift), so Agent Harbor needs an update; `no_source`: Agent Harbor reads
   * no limits for this kind of account.
   */
  kind: 'reauth' | 'update' | 'no_source';
  /** `error` for reauth, `warning` for update, `info` for no_source. */
  tone: 'error' | 'warning' | 'info';
  /** The headline, naming the account. */
  title: string;
  /** One sentence: what happened and what it means for the readings. */
  text: string;
  /** The command that fixes it, shown as code; `null` when none applies. */
  command: string | null;
  /** A page that helps (the provider's key dashboard); `null` when none. */
  href: string | null;
  /** The link's text. */
  hrefLabel: string | null;
}

/**
 * Coding-plan providers re-authenticate by minting a new key on their
 * dashboard and adding it again (`specs/Account-Onboarding.md`); the provider
 * key `ah accounts add` takes and the dashboard, as
 * `ah_subscriptions::coding_plan` records them.
 */
const KEY_PLAN_REAUTH: Record<string, { provider: string; dashboard: string }> = {
  moonshot: { provider: 'kimi-platform', dashboard: 'https://platform.moonshot.ai' },
  'kimi-code': { provider: 'kimi', dashboard: 'https://www.kimi.com/code/console' },
  zai: { provider: 'zai', dashboard: 'https://z.ai' },
  minimax: { provider: 'minimax', dashboard: 'https://platform.minimax.io' },
};

/** Collector outcomes that mean the provider refused the credential. */
const REFUSED_OUTCOMES = new Set(['invalid', 'signed_out']);

/**
 * The guidance `account` warrants, or `null` for an account that needs
 * nothing. Re-authentication outranks an update, which outranks the
 * no-limit-source note. Built from fields the row already has; it never
 * reads or shows a credential.
 */
export function accountGuidance(account: AccountLimits): AccountGuidanceModel | null {
  const refused =
    account.signed_in === 'invalid' ||
    account.signed_in === 'signed_out' ||
    account.collectors.some(collector => REFUSED_OUTCOMES.has(collector.last_outcome ?? ''));
  if (refused) {
    const plan = KEY_PLAN_REAUTH[account.limit_provider];
    const name = account.name;
    return {
      kind: 'reauth',
      tone: 'error',
      title: format(t({ comment: 'name: the account name' })`Re-authenticate ${name}`),
      text: format(
        t`The provider no longer accepts this account’s credential (it expired or was revoked). Its limits stop updating until you sign in again; the readings below are the last ones.`,
      ),
      command: plan
        ? `ah accounts add ${plan.provider} --label ${account.name} --replace`
        : `ah credentials reauth ${account.name}`,
      href: plan?.dashboard ?? null,
      hrefLabel: plan ? format(t`Create a new API key`) : null,
    };
  }
  if (account.collectors.some(collector => collector.last_outcome === 'drift')) {
    const provider = providerLabel(account.limit_provider);
    return {
      kind: 'update',
      tone: 'warning',
      title: format(t`Update Agent Harbor to keep these limits accurate`),
      text: format(
        t({
          comment: 'provider: the provider\'s name, e.g. "ChatGPT / Codex"',
        })`${provider} changed how it reports usage, and this version cannot read the new answer. The readings below are the last ones it understood.`,
      ),
      command: null,
      href: null,
      hrefLabel: null,
    };
  }
  if (account.no_limit_source && account.limit_provider === 'unknown') {
    return {
      kind: 'no_source',
      tone: 'info',
      title: format(t`No usage limits for this account`),
      text: format(
        t`Agent Harbor does not read usage limits for this kind of account yet, so none are shown. The account still works.`,
      ),
      command: null,
      href: null,
      hrefLabel: null,
    };
  }
  return null;
}

/** An account's plan as the subscription model reads it (AL31). */
export interface SubscriptionModel {
  /** The family's display name (`Grok`, `MiniMax`). */
  familyLabel: string;
  /**
   * The tier to show: the known tier's display name, else the provider's own
   * string verbatim; `null` when no tier was stated.
   */
  tierLabel: string | null;
  /** Whether the tier is one the model does not know (shown as stated). */
  tierUnknown: boolean;
  /** The surfaces one subscription entitles (`Grok`, `Cursor`); empty until observed. */
  surfaceLabels: string[];
  /** `Grok · X Premium+`, or `Grok · Plus (unrecognized)`. */
  label: string;
}

const FAMILY_LABELS: Record<string, string> = {
  x: 'X',
  grok: 'Grok',
  cursor: 'Cursor',
  muse: 'Muse',
  meta: 'Meta AI',
  google: 'Google',
  moonshot: 'Kimi API Platform',
  'kimi-code': 'Kimi Code',
  zai: 'Z.ai GLM',
  minimax: 'MiniMax',
};

/** Display names of the tiers the subscription model knows, by canonical id. */
const TIER_LABELS: Record<string, string> = {
  'SuperGrok Heavy': 'SuperGrok Heavy',
  'x.premium': 'X Premium',
  'x.premium_plus': 'X Premium+',
};

/**
 * The card's view of `subscription`: known tiers by display name, unknown
 * ones verbatim and marked, never dropped (Subscription-Model rule).
 */
export function toSubscriptionModel(
  subscription: AccountSubscriptionView | undefined,
): SubscriptionModel | null {
  if (!subscription) return null;
  const familyLabel = FAMILY_LABELS[subscription.family] ?? subscription.family;
  const known = subscription.tier ? (TIER_LABELS[subscription.tier] ?? subscription.tier) : null;
  const tierLabel = known ?? subscription.raw_tier ?? null;
  const tierUnknown = known === null && tierLabel !== null;
  const surfaceLabels = (subscription.surfaces ?? []).map(s => FAMILY_LABELS[s] ?? s);
  const shownTier =
    tierLabel !== null && tierUnknown
      ? format(
          t({
            comment: 'tierLabel: a subscription tier as the provider names it',
          })`${tierLabel} (unrecognized)`,
        )
      : tierLabel;
  const tierPart = shownTier === null ? '' : ` · ${shownTier}`;
  return {
    familyLabel,
    tierLabel,
    tierUnknown,
    surfaceLabels,
    label: `${familyLabel}${tierPart}`,
  };
}

/** One path of a refresh record, for the card's details (AL26; AL-WEBUI-DENSE's rows). */
export interface RefreshAttemptModel {
  collector: string;
  /** `provider API`, `browser`, `agent output`, `proxy` (the setup-token probe). */
  sourceLabel: string;
  /** The outcome in words (`ok`, `error`, `provider throttled`, …). */
  outcomeLabel: string;
  /** The failure's fixed code (`status_5xx`), never a message. */
  errorCode: string | null;
  /** False for a path passed over (backing off or stopped after a failure). */
  called: boolean;
}

/**
 * An account's last refresh or last fallback, as the card shows it (AL26;
 * spec § "The fallback chain of an active refresh", "The record of a
 * refresh"): which path served, and what the paths before it answered.
 */
export interface RefreshRecordModel {
  /** `Last refresh 2m ago via browser, after provider API: error (status_5xx)`. */
  text: string;
  /** `ok` when a path served, `warning` when none did. */
  tone: 'ok' | 'warning';
  /** The device that ran the refresh (AL41), or `null` when the server does not say. */
  deviceId: string | null;
  /** The serving path's source label, or `null` when none served. */
  source: string | null;
  /** The serving collector, or `null`. */
  servedBy: string | null;
  fellBack: boolean;
  /** `scheduled`, `stale` or `manual`. */
  trigger: string;
  finishedAtMs: number;
  attempts: RefreshAttemptModel[];
}

function attemptOutcomeLabel(outcome: string): string {
  return outcome === 'ok'
    ? format(t({ ctx: 'collector outcome' })`ok`)
    : collectorOutcomeLabel(outcome);
}

/** What a path answered, in words: `provider API: error (status_5xx)`. */
function attemptPhrase(attempt: RefreshAttemptModel): string {
  const source = attempt.sourceLabel;
  const outcome = attempt.outcomeLabel;
  // The failure's fixed code (`status_5xx`), never translated.
  const code = attempt.errorCode;
  if (code) {
    return attempt.called
      ? format(
          t({
            comment:
              'source: a refresh path, e.g. "provider API"; outcome: e.g. "error"; code: a fixed error code such as "status_5xx"',
          })`${source}: ${outcome} (${code})`,
        )
      : format(
          t({
            comment:
              'source: a refresh path, e.g. "provider API"; outcome: e.g. "error"; code: a fixed error code such as "status_5xx"',
          })`${source}: ${outcome} (${code}), passed over`,
        );
  }
  return attempt.called
    ? format(
        t({
          comment: 'source: a refresh path, e.g. "provider API"; outcome: e.g. "error"',
        })`${source}: ${outcome}`,
      )
    : format(
        t({
          comment: 'source: a refresh path, e.g. "provider API"; outcome: e.g. "error"',
        })`${source}: ${outcome}, passed over`,
      );
}

/**
 * The card's model of a refresh record (`label` is `Last refresh` or `Last
 * fallback`). Only identifiers, outcomes, codes and times are copied.
 */
export function toRefreshRecordModel(
  record: AccountLastRefresh,
  label: string,
  nowMs: number,
): RefreshRecordModel {
  const attempts: RefreshAttemptModel[] = record.attempts.map(attempt => ({
    collector: attempt.collector,
    sourceLabel: sourceLabel(attempt.source),
    outcomeLabel: attemptOutcomeLabel(attempt.outcome),
    errorCode: attempt.error_code ?? null,
    called: attempt.called,
  }));
  const age = formatAge(Math.max(0, nowMs - record.finished_at_ms));
  const served = record.served_by !== undefined && record.source !== undefined;
  const source = served ? sourceLabel(record.source!) : null;
  // The paths before the one that served: what the fallback was taken for.
  const servedIndex = served
    ? attempts.findIndex(attempt => attempt.called && attempt.collector === record.served_by)
    : -1;
  const before = (servedIndex >= 0 ? attempts.slice(0, servedIndex) : attempts).map(attemptPhrase);
  // AL41: the hub's view holds every device's refreshes, so the line names
  // the device that ran it (`device_id`, which a server older than AL39 does
  // not send).
  const deviceId = record.device_id ?? null;
  const text = refreshRecordText(label, age, deviceId, served ? source : null, {
    fellBack: record.fell_back,
    before,
    outcome: record.outcome,
  });
  return {
    text,
    tone: served ? 'ok' : 'warning',
    deviceId,
    source,
    servedBy: record.served_by ?? null,
    fellBack: record.fell_back,
    trigger: record.trigger,
    finishedAtMs: record.finished_at_ms,
    attempts,
  };
}

/**
 * The sentence of a refresh record: `Last refresh 2m ago on dev-b via
 * browser, after provider API: error (status_5xx)`, or `… : no path served
 * (…)` when `source` is `null`. One whole sentence per form; `label` is
 * `Last refresh` or `Last fallback`, `before` the phrases of the paths
 * tried before.
 */
function refreshRecordText(
  label: string,
  age: string,
  deviceId: string | null,
  source: string | null,
  record: { fellBack: boolean; before: string[]; outcome: string },
): string {
  const tried = record.before.join('; ');
  if (source === null) {
    const detail = tried || attemptOutcomeLabel(record.outcome);
    return deviceId === null
      ? format(
          t({
            comment:
              'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; detail: what each path answered',
          })`${label} ${age}: no path served (${detail})`,
        )
      : format(
          t({
            comment:
              'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; deviceId: a device name; detail: what each path answered',
          })`${label} ${age} on ${deviceId}: no path served (${detail})`,
        );
  }
  if (record.fellBack && record.before.length > 0) {
    return deviceId === null
      ? format(
          t({
            comment:
              'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; source: the path that served, e.g. "browser"; tried: what the paths before it answered',
          })`${label} ${age} via ${source}, after ${tried}`,
        )
      : format(
          t({
            comment:
              'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; deviceId: a device name; source: the path that served, e.g. "browser"; tried: what the paths before it answered',
          })`${label} ${age} on ${deviceId} via ${source}, after ${tried}`,
        );
  }
  return deviceId === null
    ? format(
        t({
          comment:
            'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; source: the path that served, e.g. "browser"',
        })`${label} ${age} via ${source}`,
      )
    : format(
        t({
          comment:
            'label: "Last refresh" or "Last fallback"; age: e.g. "2m ago"; deviceId: a device name; source: the path that served, e.g. "browser"',
        })`${label} ${age} on ${deviceId} via ${source}`,
      );
}

/** `Refreshing… (started 4s ago)`, naming the device that runs it when the server says. */
function refreshingNote(
  refreshing: NonNullable<AccountLimits['refreshing']>,
  nowMs: number,
): string {
  const age = formatAge(Math.max(0, nowMs - refreshing.started_at_ms));
  const deviceId = refreshing.device_id;
  return deviceId
    ? format(
        t({
          comment: 'deviceId: a device name; age: how long ago it started, e.g. "4s ago"',
        })`Refreshing… on ${deviceId} (started ${age})`,
      )
    : format(
        t({ comment: 'age: how long ago it started, e.g. "4s ago"' })`Refreshing… (started ${age})`,
      );
}

/** Build the card of `account` at `nowMs`. Copies only whitelisted fields. */
export function toAccountCardModel(
  account: AccountLimits,
  nowMs: number,
  options: RenderOptions = {},
): AccountCardModel {
  // AL48: a superseded 5-hour row (no 5-hour limit) is shown nowhere.
  const inForce = shownWindows(account);
  // The banked-reset row is shown as a count of its own (AL27).
  const windows = orderWindows(inForce.filter(window => !isBankedResetRow(window)));
  const bankableResets = bankedResetsOf(account, nowMs, options.clock);
  const pacing = accountPacingOf(account, nowMs);
  const newest = inForce.reduce<AccountLimitWindow | null>(
    (best, window) =>
      best === null || window.observed_at_ms > best.observed_at_ms ? window : best,
    null,
  );
  const summary = account.credential_summary ?? null;
  const devices = account.credentials
    .slice()
    .sort((a, b) => b.observed_at_ms - a.observed_at_ms)
    .map(facts =>
      toCredentialDeviceModel(
        facts,
        nowMs,
        summary && summary.agent_credential.device_id === facts.device_id
          ? summary.agent_credential.label
          : null,
        options.clock,
      ),
    );
  const collectorNotes = account.collectors
    .map(collector => collectorNote(collector, nowMs, options.clock))
    .filter((note): note is string => note !== null);

  return {
    accountId: account.account_id,
    name: account.name,
    agent: account.agent,
    provider: account.limit_provider,
    providerLabel: providerLabel(account.limit_provider),
    providerMark: providerMark(account.limit_provider),
    planTier: account.plan_tier,
    planLabel: planLabel(account.plan),
    subscription: toSubscriptionModel(account.subscription),
    availability: toAvailabilityModel(account, nowMs),
    noLimitSource: account.no_limit_source,
    noObservations: !account.no_limit_source && account.windows.length === 0,
    credentialSummary: summary === null ? null : toCredentialSummaryModel(summary, nowMs),
    meters: windows.map(window => toWindowMeterModel(window, nowMs, options)),
    bankableResets,
    bankableSupported: bankableResets !== null || providerHasBankableResets(account.limit_provider),
    fiveHour: toLimitBarModel(inForce, 'rolling_5h', nowMs, options),
    noFiveHourCap: fiveHourAbsent(account) ? noFiveHourCap() : null,
    fiveHourLimitNote: fiveHourLimitNote(account.five_hour_limit, nowMs),
    weekly: toLimitBarModel(inForce, 'weekly', nowMs, options),
    pacing,
    pacingLabel: pacingLabel(pacing),
    expiry: toExpiryModel(account, nowMs, options.clock),
    provenance:
      newest === null
        ? null
        : {
            source: sourceLabel(newest.source),
            age: formatAge(Math.max(0, nowMs - newest.observed_at_ms)),
            freshness: windowFreshnessAt(newest, nowMs),
            freshnessLabel: freshnessLabel(windowFreshnessAt(newest, nowMs)),
            observedAt: formatClockTime(newest.observed_at_ms, nowMs, options.clock),
            deviceId: newest.device_id,
          },
    credential: devices[0] ?? null,
    otherDevices: devices.slice(1),
    collectorNotes,
    guidance: accountGuidance(account),
    refreshing: account.refreshing === undefined ? null : refreshingNote(account.refreshing, nowMs),
    lastRefresh: account.last_refresh
      ? toRefreshRecordModel(account.last_refresh, format(t`Last refresh`), nowMs)
      : null,
    lastFallback:
      account.last_fallback &&
      !(
        account.last_refresh?.fell_back &&
        account.last_refresh.finished_at_ms === account.last_fallback.finished_at_ms
      )
        ? toRefreshRecordModel(account.last_fallback, format(t`Last fallback`), nowMs)
        : null,
    refreshNote: isSetupToken(account) ? setupTokenRefreshNote() : null,
    refresh: account.no_limit_source
      ? null
      : toRefreshButtonModel(
          account,
          options.refreshStates?.[account.account_id],
          nowMs,
          options.clock,
        ),
    rowRefreshNote: account.no_limit_source
      ? null
      : toRowRefreshNote(
          account,
          options.refreshStates?.[account.account_id],
          newest?.observed_at_ms ?? null,
          nowMs,
          options.clock,
        ),
  };
}

/**
 * Build the page at `nowMs` (the server's time; see {@link serverNowMs}):
 * filter, then either group by provider (each group's accounts in the
 * `provider` order, AL45) or
 * list flat in the chosen order ({@link compareAccounts}; AL28).
 */
export function toDashboardModel(
  accounts: AccountLimits[],
  sort: AccountLimitsSortMode,
  filters: AccountLimitsFilters,
  nowMs: number,
  options: RenderOptions = {},
): DashboardModel {
  const shown = filterAccounts(accounts, filters, nowMs);
  const card = (account: AccountLimits) => toAccountCardModel(account, nowMs, options);
  let groups: ProviderGroupModel[];
  if (sort !== 'provider') {
    groups = [
      {
        provider: 'all',
        label: format(t`All accounts`),
        cards: sortAccounts(shown, sort, nowMs).map(card),
      },
    ];
  } else {
    const byProvider = new Map<string, AccountLimits[]>();
    for (const account of shown) {
      const list = byProvider.get(account.limit_provider) ?? [];
      list.push(account);
      byProvider.set(account.limit_provider, list);
    }
    groups = [...byProvider.entries()]
      .map(([provider, members]) => ({
        provider,
        label: providerLabel(provider),
        cards: sortAccounts(members, 'provider', nowMs).map(card),
      }))
      .sort((a, b) => a.label.localeCompare(b.label));
  }
  return {
    groups,
    totalAccounts: accounts.length,
    shownAccounts: shown.length,
    providers: providerOptions(accounts),
    placeholder:
      accounts.length === 0
        ? tablePlaceholder('empty')
        : shown.length === 0
          ? tablePlaceholder('filtered')
          : null,
    viewLine: toViewLine(options.view, nowMs, {
      ...(options.clock ? { clock: options.clock } : {}),
      ...(options.live ? { live: options.live } : {}),
    }),
    syncLine:
      options.view === undefined
        ? toSyncLine(options.syncStatus, nowMs, options.clock)
        : toPushLine(options.syncStatus, nowMs, options.clock),
  };
}

// =============================================================================
// Manual refresh (AL11b)
// =============================================================================
//
// The page tracks each account's manual refresh from three sources: its own
// `POST` (requested, then accepted with a `refresh_id`, refused with a `409`,
// or failed), and the stream's `refresh_started` / `refresh_finished`, which
// also report refreshes another client (the CLI, another window, "Refresh
// all") started. The `POST` and the events race: a fast refresh can finish
// on the stream before its `202` reaches the page, so an acceptance never
// replaces the finished state of the same `refresh_id`. Times are on the
// server's clock (`serverNowMs`), the clock `until_ms` is on.

/** A refresh code the server sends (`refresh_reason` in the REST contract). */
type RefreshCode = string;

/** One account's manual refresh, as the page knows it. */
export type AccountRefreshState =
  /** The page's `POST` is on its way. */
  | { phase: 'requesting'; sinceMs: number }
  /**
   * Accepted or started; `refreshId` is `null` when another refresh holds
   * the account. `started` once the account's own `refresh_started`
   * arrived; until then an account of a refresh of several waits for its
   * turn ("queued", AL44). `sinceMs` is when the result timeout runs from:
   * the request, then the account's own start, and while it is queued the
   * last progress of its refresh (any of its accounts starting or finishing).
   */
  | { phase: 'running'; refreshId: string | null; sinceMs: number; started?: boolean }
  /** `refresh_finished`: how it went. */
  | {
      phase: 'finished';
      refreshId: string;
      outcome: RefreshCode;
      windows: number;
      untilMs: number | null;
      detail: string | null;
      atMs: number;
      /**
       * The hub's part (AL41): while the page shows the hub's view, a
       * refresh that read the account is `waiting` until the daemon's
       * `refresh_pushed` says the hub has its rows (`acked`) or not
       * (`failed`). Absent when the page shows a local copy, whose reading
       * is in once the refresh ends.
       */
      push?: 'waiting' | 'acked' | 'failed';
    }
  /** A `409`, or an account a refresh of all accounts skipped. */
  | {
      phase: 'refused';
      reason: RefreshCode;
      untilMs: number | null;
      detail: string | null;
      atMs: number;
    }
  /** The `POST` failed otherwise (a `404`, a `503`, the network). */
  | { phase: 'failed'; message: string; atMs: number };

/** Every account's refresh, by account id. */
export type RefreshStates = Readonly<Record<string, AccountRefreshState>>;

/**
 * How long a running refresh disables its button without hearing back. A
 * refresh reports on the stream; while the stream is down (the page polls)
 * or after it reconnected, its `refresh_finished` can be lost, and the button
 * must not stay disabled for good. The CLI waits as long by default
 * (`--timeout-seconds 120`).
 */
export const REFRESH_RESULT_TIMEOUT_MS = 120 * SECOND_MS;

function withState(
  states: RefreshStates,
  accountId: string,
  state: AccountRefreshState,
): RefreshStates {
  return { ...states, [accountId]: state };
}

/** The page sent `POST /account-limits/{accountId}/refresh`. */
export function refreshRequested(
  states: RefreshStates,
  accountId: string,
  nowMs: number,
): RefreshStates {
  return withState(states, accountId, { phase: 'requesting', sinceMs: nowMs });
}

/** `running` under `refreshId`, unless that very refresh already finished. */
function runningUnlessFinished(
  states: RefreshStates,
  accountId: string,
  refreshId: string | null,
  nowMs: number,
): RefreshStates {
  const current = states[accountId];
  if (current?.phase === 'finished' && refreshId !== null && current.refreshId === refreshId) {
    return states;
  }
  if (current?.phase === 'requesting') {
    // The result timeout runs from the request.
    return withState(states, accountId, { phase: 'running', refreshId, sinceMs: current.sinceMs });
  }
  if (
    current?.phase === 'running' &&
    (refreshId === null || current.refreshId === null || current.refreshId === refreshId)
  ) {
    // The same refresh (or one whose id was not known yet): keep its start
    // time, and learn its id.
    return refreshId === null || current.refreshId === refreshId
      ? states
      : withState(states, accountId, { ...current, refreshId });
  }
  return withState(states, accountId, { phase: 'running', refreshId, sinceMs: nowMs });
}

/**
 * A `202` to a refresh `POST`, of one account or of all: the accounts it
 * started are running (or already finished, when their events came first),
 * an account it skipped because a refresh of it already runs is running, and
 * every other skipped account is refused with its reason.
 */
export function refreshAccepted(
  states: RefreshStates,
  accepted: AccountLimitsRefreshAccepted,
  nowMs: number,
): RefreshStates {
  let next = states;
  for (const accountId of accepted.accounts) {
    next = runningUnlessFinished(next, accountId, accepted.refresh_id, nowMs);
  }
  for (const skipped of accepted.skipped ?? []) {
    next =
      skipped.reason === REFRESH_IN_PROGRESS
        ? runningUnlessFinished(next, skipped.account_id, null, nowMs)
        : withState(next, skipped.account_id, {
            phase: 'refused',
            reason: skipped.reason,
            untilMs: skipped.until_ms ?? null,
            detail: skipped.detail ?? null,
            atMs: nowMs,
          });
  }
  return next;
}

/** A `409` to `POST /account-limits/{accountId}/refresh`. */
export function refreshRefused(
  states: RefreshStates,
  accountId: string,
  refused: AccountLimitsRefreshRefused,
  nowMs: number,
): RefreshStates {
  return withState(states, accountId, {
    phase: 'refused',
    reason: refused.reason,
    untilMs: refused.until_ms ?? null,
    detail: refused.detail ?? null,
    atMs: nowMs,
  });
}

/** The `POST` failed; `message` is already in plain words ({@link refreshFailureMessage}). */
export function refreshFailed(
  states: RefreshStates,
  accountId: string,
  message: string,
  nowMs: number,
): RefreshStates {
  return withState(states, accountId, { phase: 'failed', message, atMs: nowMs });
}

/**
 * The accounts of refresh `refreshId` still queued behind its other
 * accounts: their result timeout restarts at `nowMs`, the refresh's latest
 * progress (AL44), so the last accounts of a long "Refresh all" are not
 * given up on while the accounts before them run.
 */
function withQueuedProgress(
  states: RefreshStates,
  refreshId: string,
  nowMs: number,
): RefreshStates {
  let next = states;
  for (const [accountId, state] of Object.entries(states)) {
    if (
      state.phase === 'running' &&
      !state.started &&
      state.refreshId === refreshId &&
      state.sinceMs < nowMs
    ) {
      next = withState(next, accountId, { ...state, sinceMs: nowMs });
    }
  }
  return next;
}

/** The stream's `refresh_started`, from this page's refresh or anyone else's. */
export function applyRefreshStarted(
  states: RefreshStates,
  event: AccountLimitsRefreshStarted,
): RefreshStates {
  // An unattended refresh (AL25) never takes over an operator's refresh
  // that is being requested or running.
  const current = states[event.account_id];
  if (
    event.trigger !== undefined &&
    (current?.phase === 'requesting' || current?.phase === 'running')
  ) {
    return states;
  }
  const next = runningUnlessFinished(states, event.account_id, event.refresh_id, event.now_ms);
  const running = next[event.account_id];
  if (running?.phase !== 'running' || running.refreshId !== event.refresh_id) return next;
  // The account's own turn began (AL44): no longer queued, and its result
  // timeout runs from now.
  const started = withState(next, event.account_id, {
    ...running,
    started: true,
    sinceMs: event.now_ms,
  });
  return event.trigger === undefined
    ? withQueuedProgress(started, event.refresh_id, event.now_ms)
    : started;
}

/** Options of {@link applyRefreshFinished}. */
export interface RefreshFinishedOptions {
  /**
   * The page shows the hub's view (AL41): a refresh that read the account
   * waits for `refresh_pushed` before its outcome line says the hub has
   * the reading.
   */
  awaitPush?: boolean;
}

/** The stream's `refresh_finished`. The windows it read arrive as `window_updated`. */
export function applyRefreshFinished(
  states: RefreshStates,
  event: AccountLimitsRefreshFinished,
  options: RefreshFinishedOptions = {},
): RefreshStates {
  // An unattended refresh (AL25: `trigger` set) shows as running while it
  // runs, and leaves no outcome behind: nobody pressed the button.
  if (event.trigger !== undefined) {
    const current = states[event.account_id];
    if (current?.phase === 'running' && current.refreshId === event.refresh_id) {
      const { [event.account_id]: _ended, ...rest } = states;
      return rest;
    }
    return states;
  }
  return withState(withQueuedProgress(states, event.refresh_id, event.now_ms), event.account_id, {
    phase: 'finished',
    refreshId: event.refresh_id,
    outcome: event.outcome,
    windows: event.windows,
    untilMs: event.until_ms ?? null,
    detail: event.detail ?? null,
    atMs: event.now_ms,
    ...(options.awaitPush && event.outcome === 'ok' ? { push: 'waiting' as const } : {}),
  });
}

/**
 * The stream's `refresh_pushed` (AL40, applied from AL41): the daemon pushed
 * a manual refresh's rows to the hub, and the hub acknowledged them or not.
 * Only the refresh it names, and only while its outcome waits for it; a
 * refresh the page did not wait for (a local copy was shown) is unchanged.
 */
export function applyRefreshPushed(
  states: RefreshStates,
  event: AccountLimitsRefreshPushed,
): RefreshStates {
  const current = states[event.account_id];
  if (
    current?.phase !== 'finished' ||
    current.refreshId !== event.refresh_id ||
    current.push !== 'waiting'
  ) {
    return states;
  }
  return withState(states, event.account_id, {
    ...current,
    push: event.acked ? 'acked' : 'failed',
  });
}

/** `refresh_reason::IN_PROGRESS`: a refresh of all accounts skipped a running one. */
const REFRESH_IN_PROGRESS = 'in_progress';

/** Codes after which no refresh can run until `untilMs`: the button waits. */
const TIMED_CODES: ReadonlySet<RefreshCode> = new Set(['backoff', 'host_cap', 'throttled']);

/** How a refresh's outcome reads: the tone the View colors it with. */
export type RefreshTone = 'progress' | 'ok' | 'info' | 'warning' | 'error';

/** The Refresh button of one card and the line under it. */
export interface RefreshButtonModel {
  /** `Refresh`, or `Refreshing…` while it runs. */
  label: string;
  /** The accessible name: `Refresh limits of work-a (claude)`. */
  ariaLabel: string;
  /** No refresh can be asked for now (one runs, or a backoff holds). */
  disabled: boolean;
  /** A refresh runs (`aria-busy`). */
  busy: boolean;
  /** The outcome in plain words, for the polite live region; `null` when there is none. */
  status: string | null;
  tone: RefreshTone | null;
}

/**
 * The card note of a setup-token account (AL25; spec § "Staleness-triggered
 * refresh and the setup-token probe").
 */
export const SETUP_TOKEN_REFRESH_NOTE =
  'Kept current by a bounded one-token probe; a Claude Code /login (OAuth) credential is ' +
  'refreshed for free';

/** {@link SETUP_TOKEN_REFRESH_NOTE} in the interface language. */
function setupTokenRefreshNote(): string {
  return format(
    t`Kept current by a bounded one-token probe; a Claude Code /login (OAuth) credential is refreshed for free`,
  );
}

/** Whether the account's agent credential is a Claude setup token. */
function isSetupToken(account: AccountLimits): boolean {
  return account.credential_summary?.agent_credential.kind === 'setup_token';
}

/**
 * A refresh code in plain words, as `ah credentials status --refresh` words
 * it (`refresh_phrase` in `crates/ah-cli/src/credentials/status.rs`), with
 * the time a wait ends on the browser's clock. Unknown codes (a later
 * collector may add some) are named, never guessed at.
 */
export function refreshPhrase(
  account: AccountLimits,
  code: RefreshCode,
  untilMs: number | null,
  detail: string | null,
  windows: number,
  nowMs: number,
  clock: ClockFormat = {},
): { text: string; tone: RefreshTone } {
  const until = untilMs === null ? null : formatClockTime(untilMs, nowMs, clock);
  switch (code) {
    case 'ok':
      // A setup token's only active path is the probe (AL25).
      if (isSetupToken(account)) {
        return {
          text: format(
            tn(
              'Refreshed by a one-token probe of the Messages API ({$windows} window)',
              'Refreshed by a one-token probe of the Messages API ({$windows} windows)',
              { windows },
              { comment: 'windows: the number of limit windows the refresh read' },
            ),
          ),
          tone: 'ok',
        };
      }
      return {
        text: format(
          tn(
            'Refreshed from the provider API ({$windows} window)',
            'Refreshed from the provider API ({$windows} windows)',
            { windows },
            { comment: 'windows: the number of limit windows the refresh read' },
          ),
        ),
        tone: 'ok',
      };
    case 'no_collector':
      if (detail === 'probe_excluded') {
        return {
          text: format(
            t({
              comment: 'the parenthesized text is a configuration key, not translated',
            })`Not refreshed: probes are turned off for this account (credentials.account-limits.probe.exclude-accounts)`,
          ),
          tone: 'info',
        };
      }
      return isSetupToken(account)
        ? {
            text: format(
              t`No refresh source: a Claude setup token can't read the usage API, and this daemon runs no setup-token probe. Its limits appear when the proxy carries the account's traffic.`,
            ),
            tone: 'info',
          }
        : { text: format(t`No refresh source yet for this account`), tone: 'info' };
    case 'unsupported':
      // A collector that could not serve the account, or a usage endpoint's
      // 403 (`no_usage_scope`): the credential may still serve inference.
      return {
        text: format(t`No refresh source yet: this credential can't read the provider's usage`),
        tone: 'info',
      };
    case 'awaiting_agent_refresh':
      return {
        text: format(
          t`The access token has expired; the agent renews it the next time it runs with this account`,
        ),
        tone: 'info',
      };
    case 'credential_unavailable':
      return {
        text:
          detail === 'credential_encrypted'
            ? format(t`The stored credential is encrypted and the daemon can't open it`)
            : detail === 'credential_missing'
              ? format(t`No credential is stored for this account`)
              : detail === 'credential_unhealthy'
                ? format(
                    t({
                      comment: '"ah credentials verify" is a command, not translated',
                    })`Not probed: the registry reports this credential unhealthy; run ah credentials verify`,
                  )
                : format(t`The stored credential can't be used for a refresh`),
        tone: 'info',
      };
    case 'backoff':
      if (detail === 'probe_min_interval') {
        return {
          text:
            until === null
              ? format(t`Probed recently; next probe allowed later`)
              : format(
                  t({
                    comment: 'until: a local clock time such as "14:32"',
                  })`Probed recently; next probe allowed at ${until}`,
                ),
          tone: 'warning',
        };
      }
      return {
        text:
          until === null
            ? format(t`Backing off`)
            : format(
                t({
                  comment: 'until: a local clock time such as "14:32"',
                })`Backing off until ${until}`,
              ),
        tone: 'warning',
      };
    case 'host_cap':
      return {
        text:
          until === null
            ? format(t`This device made its calls to the provider this minute; try again shortly`)
            : format(
                t({
                  comment: 'until: a local clock time such as "14:32"',
                })`This device made its calls to the provider this minute; try again at ${until}`,
              ),
        tone: 'warning',
      };
    case 'throttled':
      return {
        text:
          until === null
            ? format(t`The provider asked to wait`)
            : format(
                t({
                  comment: 'until: a local clock time such as "14:32"',
                })`The provider asked to wait until ${until}`,
              ),
        tone: 'warning',
      };
    case 'signed_out':
      return {
        text: format(
          t`The provider says the account is signed out; refresh stops until its credential changes`,
        ),
        tone: 'error',
      };
    case 'invalid':
      return {
        text: format(t`The provider refused the credential; refresh stops until it changes`),
        tone: 'error',
      };
    case 'drift':
      return {
        text: format(t`The provider's answer changed shape; the collector needs an update`),
        tone: 'error',
      };
    case 'error':
      return { text: format(t`The call failed; try again later`), tone: 'error' };
    case 'settings_invalid':
      return {
        text: format(t`The daemon's account limits configuration could not be read`),
        tone: 'error',
      };
    case REFRESH_IN_PROGRESS:
      return { text: format(t`A refresh of this account is already running`), tone: 'progress' };
    default:
      return {
        text: format(
          t({
            comment: 'code: a refresh code the server sent, not translated',
          })`Not refreshed (${code})`,
        ),
        tone: 'warning',
      };
  }
}

/**
 * Why a refresh `POST` failed, in plain words, from its HTTP status (`null`
 * when it never got an answer).
 */
export function refreshFailureMessage(status: number | null): string {
  switch (status) {
    case 401:
      // The cookie is accepted on a refresh POST only same-origin and with
      // `X-AH-Requested-With: webui`; a window that reads the list may still
      // be refused here (a cross-origin dev setup, an expired session).
      return format(
        t({
          comment: '"ah webui --open" is a command, not translated',
        })`The daemon didn't accept this window's sign-in for a refresh; run ah webui --open`,
      );
    case 404:
      return format(t`This account is no longer in the credential registry`);
    case 503:
      return format(t`No refresh is possible here: refresh runs in the Agent Harbor daemon`);
    case null:
      return format(t`Could not reach the daemon to refresh`);
    default: {
      const httpStatus = String(status);
      return format(
        t({
          comment: 'httpStatus: an HTTP status code such as 500',
        })`The refresh request failed (HTTP ${httpStatus})`,
      );
    }
  }
}

/**
 * The outcome line of a refresh that read the account while the page shows
 * the hub's view (AL41; spec § WebUI dashboard, "The view line"): the
 * reading is in the hub's view only once the hub acknowledged it, so the
 * line says so only after `refresh_pushed`. A push that never reports back
 * (the stream dropped meanwhile) is given up on after
 * {@link REFRESH_RESULT_TIMEOUT_MS}, like a refresh.
 */
function pushPhrase(
  state: Extract<AccountRefreshState, { phase: 'finished' }>,
  phrase: { text: string; tone: RefreshTone },
  nowMs: number,
): { text: string; tone: RefreshTone } {
  const outcome = phrase.text;
  switch (state.push) {
    case undefined:
      return phrase;
    case 'acked':
      return {
        text: format(
          t({
            comment:
              'outcome: how the refresh went, e.g. "Refreshed from the provider API (3 windows)"',
          })`${outcome}; the hub has it`,
        ),
        tone: phrase.tone,
      };
    case 'failed':
      return {
        text: format(
          t({
            comment:
              'outcome: how the refresh went, e.g. "Refreshed from the provider API (3 windows)"',
          })`${outcome} on this device; the hub has not acknowledged it yet`,
        ),
        tone: 'warning',
      };
  }
  // `waiting`
  return nowMs - state.atMs >= REFRESH_RESULT_TIMEOUT_MS
    ? {
        text: format(
          t({
            comment:
              'outcome: how the refresh went, e.g. "Refreshed from the provider API (3 windows)"',
          })`${outcome} on this device; the hub has not confirmed it yet`,
        ),
        tone: 'warning',
      }
    : {
        text: format(
          t({
            comment:
              'outcome: how the refresh went, e.g. "Refreshed from the provider API (3 windows)"',
          })`${outcome} on this device; sending it to the hub…`,
        ),
        tone: 'progress',
      };
}

/** The Refresh button of `account` at `nowMs` (the server's clock). */
export function toRefreshButtonModel(
  account: AccountLimits,
  state: AccountRefreshState | undefined,
  nowMs: number,
  clock: ClockFormat = {},
): RefreshButtonModel {
  // The agent too: two agents' accounts can share a name (`claude:work-a`,
  // `codex:work-a`).
  const name = account.name;
  const agent = account.agent;
  const ariaLabel = format(
    t({
      comment: 'name: the account name; agent: the agent, e.g. "claude"',
    })`Refresh limits of ${name} (${agent})`,
  );
  const idle: RefreshButtonModel = {
    label: format(t({ ctx: 'verb' })`Refresh`),
    ariaLabel,
    disabled: false,
    busy: false,
    status: null,
    tone: null,
  };
  if (state === undefined) return idle;
  switch (state.phase) {
    case 'requesting':
    case 'running': {
      if (nowMs - state.sinceMs >= REFRESH_RESULT_TIMEOUT_MS) {
        return {
          ...idle,
          status: format(t`No result reached this page; the limits show what is stored`),
          tone: 'warning',
        };
      }
      return {
        ...idle,
        label: refreshingLabel(),
        disabled: true,
        busy: true,
        status: refreshingLabel(),
        tone: 'progress',
      };
    }
    case 'failed':
      return { ...idle, status: state.message, tone: 'error' };
    case 'finished':
    case 'refused': {
      const code = state.phase === 'finished' ? state.outcome : state.reason;
      const windows = state.phase === 'finished' ? state.windows : 0;
      if (TIMED_CODES.has(code) && state.untilMs !== null && state.untilMs <= nowMs) {
        // The wait is over: the button is back, and a stale "until" is not shown.
        return idle;
      }
      const phrase = refreshPhrase(
        account,
        code,
        state.untilMs,
        state.detail,
        windows,
        nowMs,
        clock,
      );
      const pushed = state.phase === 'finished' ? pushPhrase(state, phrase, nowMs) : phrase;
      return {
        ...idle,
        disabled: TIMED_CODES.has(code) && state.untilMs !== null,
        status: pushed.text,
        tone: pushed.tone,
      };
    }
  }
}

/** The row's word on a manual refresh (AL44, "Refresh all, per row"). */
export interface RowRefreshNoteModel {
  /** `queued`, or a short reason: `no refresh path`, `backing off until 14:32`. */
  text: string;
  tone: RefreshTone;
  /** The full sentence, for the hover text and assistive technology. */
  title: string;
}

/**
 * A refresh code in a few words for the dense row (AL44), the short form of
 * {@link refreshPhrase}; `null` for a code that is no reason not to refresh.
 */
function shortRefreshReason(
  code: RefreshCode,
  untilMs: number | null,
  detail: string | null,
  nowMs: number,
  clock: ClockFormat,
): string | null {
  const until = untilMs === null ? null : formatClockTime(untilMs, nowMs, clock);
  switch (code) {
    case 'ok':
    case REFRESH_IN_PROGRESS:
      return null;
    case 'no_collector':
      return detail === 'probe_excluded' ? format(t`probe turned off`) : format(t`no refresh path`);
    case 'unsupported':
      return format(t`no usage access`);
    case 'awaiting_agent_refresh':
      return format(t`token expired`);
    case 'credential_unavailable':
      return format(t`credential unavailable`);
    case 'backoff':
      if (detail === 'probe_min_interval') {
        return until === null
          ? format(t`probed recently`)
          : format(
              t({
                comment: 'until: a local clock time such as "14:32"',
              })`probed recently until ${until}`,
            );
      }
      return until === null
        ? format(t`backing off`)
        : format(
            t({ comment: 'until: a local clock time such as "14:32"' })`backing off until ${until}`,
          );
    case 'host_cap':
      return until === null
        ? format(t`rate-capped`)
        : format(
            t({ comment: 'until: a local clock time such as "14:32"' })`rate-capped until ${until}`,
          );
    case 'throttled':
      return until === null
        ? format(t`throttled`)
        : format(
            t({ comment: 'until: a local clock time such as "14:32"' })`throttled until ${until}`,
          );
    case 'signed_out':
      return signedOutWord();
    case 'invalid':
      return credentialRefusedWord();
    case 'drift':
      return format(t`collector outdated`);
    case 'error':
      return refreshFailedWord();
    case 'settings_invalid':
      return format(t`settings unreadable`);
    default:
      return format(
        t({
          comment: 'code: a refresh code the server sent, not translated',
        })`not refreshed (${code})`,
      );
  }
}

/**
 * The dense row's word on the account's manual refresh at `nowMs` (AL44):
 * `queued` while an accepted account of a refresh of several waits for its
 * turn, or the short reason the account was not refreshed (skipped, refused,
 * or ended without a reading), with the outcome line's sentence as its
 * title. `null` when there is nothing to say: no refresh, one that read the
 * account, one that runs (the row shows "Refreshing…"), a wait that is over,
 * and once a reading newer than the outcome arrived (`newestObservedAtMs`):
 * the row's own age then speaks for it.
 */
export function toRowRefreshNote(
  account: AccountLimits,
  state: AccountRefreshState | undefined,
  newestObservedAtMs: number | null,
  nowMs: number,
  clock: ClockFormat = {},
): RowRefreshNoteModel | null {
  if (state === undefined) return null;
  if (state.phase === 'requesting') return null;
  if (state.phase === 'running') {
    if (state.started || account.refreshing !== undefined) return null;
    if (state.refreshId === null) return null;
    if (nowMs - state.sinceMs >= REFRESH_RESULT_TIMEOUT_MS) return null;
    return {
      text: format(t({ ctx: 'refresh state' })`queued`),
      tone: 'progress',
      title: format(
        t`Waiting for its turn in this refresh (the provider allows six calls a minute)`,
      ),
    };
  }
  if (newestObservedAtMs !== null && newestObservedAtMs >= state.atMs) return null;
  if (state.phase === 'failed') {
    return { text: refreshFailedWord(), tone: 'error', title: notRefreshedTitle(state.message) };
  }
  const code = state.phase === 'finished' ? state.outcome : state.reason;
  if (TIMED_CODES.has(code) && state.untilMs !== null && state.untilMs <= nowMs) return null;
  const text = shortRefreshReason(code, state.untilMs, state.detail, nowMs, clock);
  if (text === null) return null;
  const phrase = refreshPhrase(
    account,
    code,
    state.untilMs,
    state.detail,
    state.phase === 'finished' ? state.windows : 0,
    nowMs,
    clock,
  );
  return { text, tone: phrase.tone, title: notRefreshedTitle(phrase.text) };
}

/** The dense row note's hover sentence: `Not refreshed: <why>`. */
function notRefreshedTitle(why: string): string {
  return format(
    t({
      comment: 'why: a sentence saying why, e.g. "The provider asked to wait until 14:32"',
    })`Not refreshed: ${why}`,
  );
}

/** What the page's "Refresh all" request is doing. */
export type RefreshAllState =
  | { phase: 'idle' }
  | { phase: 'requesting' }
  | { phase: 'accepted'; started: number; skipped: number }
  | { phase: 'failed'; message: string };

/** The "Refresh all" button and its summary line. */
export interface RefreshAllModel {
  label: string;
  disabled: boolean;
  busy: boolean;
  /** For the polite live region: `Refreshing 2 accounts; 3 not refreshed (see each card)`. */
  status: string | null;
}

/**
 * The "Refresh all" button: disabled while its request is on its way and
 * while any account's refresh runs (each card says how its own went).
 */
export function toRefreshAllModel(
  state: RefreshAllState,
  states: RefreshStates,
  nowMs: number,
): RefreshAllModel {
  const anyRunning = Object.values(states).some(
    entry =>
      (entry.phase === 'requesting' || entry.phase === 'running') &&
      nowMs - entry.sinceMs < REFRESH_RESULT_TIMEOUT_MS,
  );
  const busy = state.phase === 'requesting' || anyRunning;
  let status: string | null = null;
  if (state.phase === 'requesting') status = format(t`Asking the daemon to refresh every account…`);
  else if (state.phase === 'failed') status = state.message;
  else if (state.phase === 'accepted') {
    const count = state.started;
    const startedText =
      count === 0
        ? format(t`No account could be refreshed now`)
        : anyRunning
          ? format(tn('Refreshing {$count} account', 'Refreshing {$count} accounts', { count }))
          : format(tn('Refreshed {$count} account', 'Refreshed {$count} accounts', { count }));
    const skipped = state.skipped;
    status =
      skipped === 0
        ? startedText
        : format(
            tn(
              '{$startedText}; {$skipped} account not refreshed (each row says why)',
              '{$startedText}; {$skipped} accounts not refreshed (each row says why)',
              { skipped, startedText },
              {
                comment:
                  'startedText: how many accounts the refresh started, e.g. "Refreshing 2 accounts"; skipped: how many it did not',
              },
            ),
          );
  }
  return {
    label: busy ? refreshingLabel() : format(t`Refresh all`),
    disabled: busy,
    busy,
    status,
  };
}

// =============================================================================
// The Credentials page's summary and link (AL7)
// =============================================================================

/** The dashboard route. */
export const ACCOUNT_LIMITS_PATH = '/portal/account-limits';

/**
 * The link to an account's card: `/portal/account-limits#<account_id>`, the
 * id percent-encoded (`claude%3Awork-a`) so any account name is a valid
 * fragment. {@link accountIdFromHash} reads it back.
 */
export function accountLimitsCardHref(accountId: string): string {
  return `${ACCOUNT_LIMITS_PATH}#${encodeURIComponent(accountId)}`;
}

/**
 * The account a location hash (`#claude%3Awork-a`, or the bare
 * `#claude:work-a`) names, or `null` for an empty or malformed hash.
 */
export function accountIdFromHash(hash: string): string | null {
  const fragment = hash.startsWith('#') ? hash.slice(1) : hash;
  if (fragment === '') return null;
  try {
    return decodeURIComponent(fragment);
  } catch {
    return null;
  }
}

/** The most constraining window of a summary, ready to draw. */
export interface SummaryWindowModel {
  label: string;
  percentLabel: string;
  tone: LimitTone;
  resetLabel: string | null;
}

/** One credential's limits summary on the Credentials page. */
export interface LimitsSummaryModel {
  accountId: string;
  /** The account's card on the dashboard. */
  href: string;
  availability: AvailabilityModel;
  /** `null` when no window has a share or a limit (none observed, or credits only). */
  worstWindow: SummaryWindowModel | null;
}

/**
 * Build a `limits_summary` (`GET /api/v1/credentials`) at `nowMs`, with the
 * dashboard's own wording, so the two pages say the same thing. Only the
 * whitelisted fields are read.
 */
export function toLimitsSummaryModel(
  summary: CredentialLimitsSummary,
  nowMs: number,
  options: RenderOptions = {},
): LimitsSummaryModel {
  const window = summary.worst_window;
  let worstWindow: SummaryWindowModel | null = null;
  if (window !== null) {
    const meter = toWindowMeterModel(window, nowMs, options);
    let percentLabel = meter.percentLabel;
    if (meter.display === 'balance') percentLabel = meter.balanceLabel ?? '';
    // AL51: a rolled-over window reads its reset time, not a presumed share.
    else if (meter.display === 'reset') percentLabel = rolledOverCellLabel(meter.resetClock);
    worstWindow = {
      label: meter.label,
      percentLabel,
      tone: meter.tone,
      resetLabel: meter.resetLabel,
    };
  }
  return {
    accountId: summary.account_id,
    href: accountLimitsCardHref(summary.account_id),
    availability: availabilityModelOf(summary.availability, summary.no_limit_source, nowMs),
    worstWindow,
  };
}
