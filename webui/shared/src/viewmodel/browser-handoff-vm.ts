/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Browser Handoff ViewModel: the WebUI's side of BRW-AREQ2
 * (specs/Browser-Automation/Browser-Command.md § "Handing the page to a
 * person").
 *
 * When an `ah browser` script meets a captcha, a login wall or a bot check it
 * raises a person-answered Notification Routing request addressed to the
 * organization's `operator` role. This VM holds the pending ones, so the
 * signed-in person can open the live page and answer from any device that
 * reaches the WebUI:
 *
 * - **Open the live page** goes to the daemon's authenticated proxy of the
 *   remote view, `/api/v1/notifications/{id}/remote-view` (same origin, behind
 *   the WebUI session cookie; its WebSocket is `…/remote-view/ws`). The raw
 *   `payload.extras.visual_handoff_url` is a loopback URL whose path token is
 *   the handoff's secret: it is never rendered or linked here, and
 *   {@link handoffViewUrl} does not take it as input.
 * - **Done / Decline** answer in the inbox:
 *   `POST /api/v1/notifications/{id}/respond` with a `selection` of `done` or
 *   `decline`. The daemon accepts that only with the person's UI credential
 *   (the WebUI cookie on a same-origin request); a refusal (`403`) is shown
 *   on the card and the request stays open.
 *
 * Pure ViewModel (the pattern of `login-request-vm.ts`): no framework imports,
 * all I/O through injected callbacks, so it is tested deterministically.
 */

import { format, t } from '../l10n';

// =============================================================================
// Wire types (the subset of `ah_notification_routing::Notification` used here)
// =============================================================================

/** Lifecycle state of a routed notification (`NotificationState`, snake_case). */
export type RoutedNotificationState =
  | 'pending'
  | 'routing'
  | 'delivering'
  | 'awaiting_response'
  | 'completed'
  | 'failed'
  | 'expired'
  | 'retracted';

/**
 * The measurements a handoff carries (`payload.extras.handoff`; the table of
 * specs/Browser-Automation/Browser-Command.md § "Measurements"); partial.
 */
export interface HandoffMeasurements {
  site?: string;
  page_url?: string;
  profile?: string;
  kind?: string;
  /** The script called `requestHumanAttention` (RFC 3339). */
  challenge_raised_at?: string;
  /** The person first used the view, or answered without it. */
  taken_over_at?: string | null;
  /** `remote_view` or `response`. */
  takeover_via?: string | null;
  /** The person's answer was recorded, or the handoff ended without one. */
  finished_at?: string | null;
  /** `pending`, `done`, `declined`, `timeout`, `cancelled`, `failed`. */
  outcome?: string;
  /** Whether the flow completed after the handoff; `null` while unknown. */
  completed?: boolean | null;
  challenge_to_takeover_secs?: number | null;
  person_secs?: number | null;
  [key: string]: unknown;
}

/** A Notification Routing notification as `GET /api/v1/notifications` returns it. */
export interface RoutedNotification {
  id: string;
  kind: string;
  urgency?: string;
  state: RoutedNotificationState | string;
  created_at?: string;
  expires_at?: string | null;
  payload: {
    title: string;
    body?: string | null;
    body_format?: string;
    extras?: {
      answer_by?: string;
      attention_kind?: string;
      handoff?: HandoffMeasurements;
      [key: string]: unknown;
    } | null;
  };
}

/** The person's two answers to a handoff. */
export type HandoffChoice = 'done' | 'decline';

/** Body of `POST /api/v1/notifications/{id}/respond` for a handoff. */
export interface HandoffResponseBody {
  kind: 'selection';
  choice_id: HandoffChoice;
}

// =============================================================================
// Pure helpers
// =============================================================================

/** The notification kinds a browser handoff is published as (`HANDOFF_KINDS`). */
export const HANDOFF_KINDS: readonly string[] = [
  'AutomationCaptcha',
  'AutomationTwoFactor',
  'AutomationLoginExpired',
  'AutomationAttention',
];

/** States after which a handoff can no longer be answered. */
const TERMINAL_STATES: readonly string[] = ['completed', 'failed', 'expired', 'retracted'];

/**
 * Whether `notification` is a browser handoff the person still has to answer:
 * person-answered (`payload.extras.answer_by === "person"`), of one of the
 * handoff kinds, and not in a terminal state.
 */
export function isBrowserHandoff(notification: RoutedNotification): boolean {
  return (
    notification.payload?.extras?.answer_by === 'person' &&
    HANDOFF_KINDS.includes(notification.kind) &&
    !TERMINAL_STATES.includes(notification.state)
  );
}

/**
 * The daemon-proxied live view of handoff `id`. Built from the request id
 * only, so the loopback view URL (the secret) can never leak into a link.
 */
export function handoffViewUrl(id: string): string {
  return `/api/v1/notifications/${encodeURIComponent(id)}/remote-view`;
}

/** The `/respond` body for `choice`. */
export function handoffResponseBody(choice: HandoffChoice): HandoffResponseBody {
  return { kind: 'selection', choice_id: choice };
}

/** A short human label for a handoff kind. */
export function handoffKindLabel(kind: string): string {
  switch (kind) {
    case 'AutomationCaptcha':
      return format(t({ ctx: 'browser handoff kind' })`Captcha`);
    case 'AutomationTwoFactor':
      return format(t({ ctx: 'browser handoff kind' })`Second factor`);
    case 'AutomationLoginExpired':
      return format(t({ ctx: 'browser handoff kind' })`Sign-in needed`);
    default:
      return format(t({ ctx: 'browser handoff kind' })`Needs a look`);
  }
}

/** How many finished handoffs the card keeps showing, and for how long. */
export const RECENT_HANDOFFS_MAX = 5;
export const RECENT_HANDOFFS_WINDOW_MS = 24 * 60 * 60 * 1000;

/**
 * Whether `notification` is a browser handoff that has ended (answered,
 * declined, expired, withdrawn) and carries its measurements: shown among the
 * recent handoffs with their final timings.
 */
export function isFinishedBrowserHandoff(notification: RoutedNotification): boolean {
  return (
    notification.payload?.extras?.answer_by === 'person' &&
    HANDOFF_KINDS.includes(notification.kind) &&
    TERMINAL_STATES.includes(notification.state) &&
    typeof notification.payload.extras?.handoff?.challenge_raised_at === 'string'
  );
}

/** `secs` as a short duration: `45 s`, `3 min 5 s`, `2 h 10 min`. */
export function formatHandoffDuration(secs: number): string {
  const total = Math.max(0, Math.round(secs));
  if (total < 60) {
    const seconds = total;
    return format(
      t({ comment: 'seconds: a whole number of seconds ("s" abbreviates seconds)' })`${seconds} s`,
    );
  }
  if (total < 3600) {
    const minutes = Math.floor(total / 60);
    const seconds = total % 60;
    return seconds === 0
      ? format(
          t({
            comment: 'minutes: a whole number of minutes ("min" abbreviates minutes)',
          })`${minutes} min`,
        )
      : format(
          t({
            comment: 'minutes, seconds: whole minutes and seconds ("min" and "s" abbreviate them)',
          })`${minutes} min ${seconds} s`,
        );
  }
  // Hours are unbounded: pre-formatted so English keeps its ungrouped digits.
  const hours = String(Math.floor(total / 3600));
  const minutes = Math.floor((total % 3600) / 60);
  return minutes === 0
    ? format(t({ comment: 'hours: a whole number of hours ("h" abbreviates hours)' })`${hours} h`)
    : format(
        t({
          comment: 'hours, minutes: whole hours and minutes ("h" and "min" abbreviate them)',
        })`${hours} h ${minutes} min`,
      );
}

/** Seconds from `from` to `to` (RFC 3339 strings), or `undefined`. */
function secondsBetween(
  from: string | null | undefined,
  to: string | null | undefined,
): number | undefined {
  if (!from || !to) return undefined;
  const a = Date.parse(from);
  const b = Date.parse(to);
  return Number.isFinite(a) && Number.isFinite(b) ? (b - a) / 1000 : undefined;
}

/** One line of a handoff's timings. */
export interface HandoffTiming {
  /** `requested`, `taken_over`, `person`, `finished`. */
  key: 'requested' | 'taken_over' | 'person' | 'finished';
  label: string;
  value: string;
}

/** A short human label for a handoff's outcome. */
export function handoffOutcomeLabel(outcome: string | undefined): string {
  switch (outcome) {
    case 'done':
      return format(t({ ctx: 'browser handoff outcome' })`Done`);
    case 'declined':
      return format(t({ ctx: 'browser handoff outcome' })`Declined`);
    case 'timeout':
      return format(t({ ctx: 'browser handoff outcome' })`Expired`);
    case 'cancelled':
      return format(t({ ctx: 'browser handoff outcome' })`Withdrawn`);
    case 'failed':
      return format(t({ ctx: 'browser handoff outcome' })`Failed`);
    default:
      return format(t({ ctx: 'browser handoff outcome' })`Pending`);
  }
}

/**
 * The timings of a handoff (BRW-AREQ2: the time from the challenge to the
 * person taking over, the person's time on it, and whether the flow then
 * completed), as of `now`: how long it has waited or did wait, when the
 * person took over, the person's time so far or in all, and how it ended.
 * The recorded durations (`challenge_to_takeover_secs`, `person_secs`) win
 * over ones derived from the timestamps.
 */
export function handoffTimings(m: HandoffMeasurements | undefined, now: Date): HandoffTiming[] {
  if (!m?.challenge_raised_at) return [];
  const nowIso = now.toISOString();
  const timings: HandoffTiming[] = [];
  const end = m.taken_over_at ?? m.finished_at ?? nowIso;
  const waited = m.challenge_to_takeover_secs ?? secondsBetween(m.challenge_raised_at, end);
  const raisedAt = new Date(m.challenge_raised_at);
  const at = Number.isFinite(raisedAt.getTime())
    ? raisedAt.toLocaleTimeString()
    : m.challenge_raised_at;
  // While nobody has taken over, the request says how long it has waited.
  const stillWaiting = !m.taken_over_at && !m.finished_at && waited !== undefined;
  let requestedValue = at;
  if (stillWaiting) {
    const duration = formatHandoffDuration(waited);
    requestedValue = format(
      t({
        comment:
          'at: the time the handoff was requested; duration: how long it has waited (e.g. "3 min 5 s")',
      })`${at} · waiting ${duration}`,
    );
  }
  timings.push({
    key: 'requested',
    label: format(t({ ctx: 'browser handoff timing' })`Requested`),
    value: requestedValue,
  });
  if (m.taken_over_at) {
    const via =
      m.takeover_via === 'response'
        ? format(t`answered without the view`)
        : format(t`in the live view`);
    let takenOverValue = via;
    if (waited !== undefined) {
      const duration = formatHandoffDuration(waited);
      takenOverValue = format(
        t({
          comment:
            'duration: how long the request waited (e.g. "3 min 5 s"); via: "in the live view" or "answered without the view"',
        })`after ${duration} (${via})`,
      );
    }
    timings.push({
      key: 'taken_over',
      label: format(t({ ctx: 'browser handoff timing' })`Taken over`),
      value: takenOverValue,
    });
    const person = m.person_secs ?? secondsBetween(m.taken_over_at, m.finished_at ?? nowIso);
    if (person !== undefined) {
      const duration = formatHandoffDuration(person);
      timings.push({
        key: 'person',
        label: format(t`Person's time`),
        value: m.finished_at
          ? duration
          : format(
              t({
                comment: 'duration: the person\'s time on the handoff so far (e.g. "3 min 5 s")',
              })`${duration} so far`,
            ),
      });
    }
  }
  if (m.finished_at) {
    const total = secondsBetween(m.challenge_raised_at, m.finished_at);
    const outcome = handoffOutcomeLabel(m.outcome);
    let ended = outcome;
    if (total !== undefined) {
      const duration = formatHandoffDuration(total);
      ended = format(
        t({
          comment:
            'outcome: how the handoff ended (Done, Declined, …); duration: its total time (e.g. "3 min 5 s")',
        })`${outcome} after ${duration}`,
      );
    }
    const finishedValue =
      m.completed === true
        ? format(
            t({
              comment: 'ended: how and when the handoff ended (e.g. "Done after 3 min")',
            })`${ended} · flow completed`,
          )
        : m.completed === false
          ? format(
              t({
                comment: 'ended: how and when the handoff ended (e.g. "Done after 3 min")',
              })`${ended} · flow not completed`,
            )
          : ended;
    timings.push({
      key: 'finished',
      label: format(t({ ctx: 'browser handoff timing' })`Finished`),
      value: finishedValue,
    });
  }
  return timings;
}

/** The HTTP status carried by an error a fetcher or responder threw, if any. */
function statusOf(error: unknown): number | undefined {
  if (typeof error === 'object' && error !== null && 'status' in error) {
    const status = (error as { status: unknown }).status;
    return typeof status === 'number' ? status : undefined;
  }
  return undefined;
}

/** The message shown for a refused or failed answer. */
export function answerErrorMessage(error: unknown): string {
  if (statusOf(error) === 403) {
    return format(
      t`The daemon refused the answer: sign in to the WebUI as the person and try again.`,
    );
  }
  if (error instanceof Error && error.message) {
    const detail = error.message;
    return format(
      t({
        comment: 'detail: the error message from the server or network, in English',
      })`Could not send the answer: ${detail}`,
    );
  }
  return format(t`Could not send the answer.`);
}

// =============================================================================
// ViewModel
// =============================================================================

/** Per-handoff answer state. */
export type HandoffAnswerState = 'idle' | 'submitting' | 'error';

export interface BrowserHandoffVMConfig {
  /** Fetch every notification of the operator role (unfiltered). */
  fetchNotifications?: () => Promise<RoutedNotification[]>;
  /** Send the person's answer; throws (with `status`) when refused. */
  respond?: (id: string, body: HandoffResponseBody) => Promise<void>;
}

export class BrowserHandoffVM {
  private _handoffs: RoutedNotification[] = [];
  private _recent: RoutedNotification[] = [];
  private readonly _states = new Map<string, HandoffAnswerState>();
  private readonly _errors = new Map<string, string>();

  constructor(private readonly config: BrowserHandoffVMConfig = {}) {}

  /** The pending handoffs, newest first. */
  get handoffs(): RoutedNotification[] {
    return [...this._handoffs];
  }

  get hasPending(): boolean {
    return this._handoffs.length > 0;
  }

  /**
   * The handoffs that ended in the last {@link RECENT_HANDOFFS_WINDOW_MS},
   * newest first, at most {@link RECENT_HANDOFFS_MAX}: the card shows their
   * final timings.
   */
  get recent(): RoutedNotification[] {
    return [...this._recent];
  }

  /** Replace the set from an unfiltered notification list. */
  setNotifications(rows: RoutedNotification[], now: Date = new Date()): void {
    const newestFirst = (a: RoutedNotification, b: RoutedNotification): number =>
      (b.created_at ?? '').localeCompare(a.created_at ?? '');
    const seen = new Set<string>();
    const unique = rows.filter(row => (seen.has(row.id) ? false : (seen.add(row.id), true)));
    this._handoffs = unique.filter(isBrowserHandoff).sort(newestFirst);
    this._recent = unique
      .filter(isFinishedBrowserHandoff)
      .filter(row => {
        const finished = Date.parse(
          row.payload.extras?.handoff?.finished_at ?? row.created_at ?? '',
        );
        return Number.isFinite(finished) && now.getTime() - finished <= RECENT_HANDOFFS_WINDOW_MS;
      })
      .sort(newestFirst)
      .slice(0, RECENT_HANDOFFS_MAX);
    // Forget the state of handoffs that left the set.
    const live = new Set(this._handoffs.map(h => h.id));
    for (const id of [...this._states.keys()]) {
      if (!live.has(id)) {
        this._states.delete(id);
        this._errors.delete(id);
      }
    }
  }

  /**
   * Re-read the set through the injected fetcher. `now` is the clock the
   * recent-handoffs window is measured against (the current time by default).
   */
  async refresh(now?: Date): Promise<void> {
    if (!this.config.fetchNotifications) return;
    this.setNotifications(await this.config.fetchNotifications(), now);
  }

  getState(id: string): HandoffAnswerState {
    return this._states.get(id) ?? 'idle';
  }

  getError(id: string): string | undefined {
    return this._errors.get(id);
  }

  /**
   * Answer handoff `id` with `choice`. On success the handoff leaves the set
   * (the script resumes on the person's word); on a refusal it stays, with
   * the error, so the person can retry. Returns whether it was accepted.
   */
  async answer(id: string, choice: HandoffChoice): Promise<boolean> {
    if (!this.config.respond || this.getState(id) === 'submitting') return false;
    this._states.set(id, 'submitting');
    this._errors.delete(id);
    try {
      await this.config.respond(id, handoffResponseBody(choice));
      this._handoffs = this._handoffs.filter(h => h.id !== id);
      this._states.delete(id);
      return true;
    } catch (error) {
      this._states.set(id, 'error');
      this._errors.set(id, answerErrorMessage(error));
      return false;
    }
  }
}
