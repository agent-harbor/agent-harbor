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
      return 'Captcha';
    case 'AutomationTwoFactor':
      return 'Second factor';
    case 'AutomationLoginExpired':
      return 'Sign-in needed';
    default:
      return 'Needs a look';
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
  if (total < 60) return `${total} s`;
  if (total < 3600) {
    const rest = total % 60;
    return rest === 0 ? `${Math.floor(total / 60)} min` : `${Math.floor(total / 60)} min ${rest} s`;
  }
  const minutes = Math.floor((total % 3600) / 60);
  return minutes === 0
    ? `${Math.floor(total / 3600)} h`
    : `${Math.floor(total / 3600)} h ${minutes} min`;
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
      return 'Done';
    case 'declined':
      return 'Declined';
    case 'timeout':
      return 'Expired';
    case 'cancelled':
      return 'Withdrawn';
    case 'failed':
      return 'Failed';
    default:
      return 'Pending';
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
  timings.push({
    key: 'requested',
    label: 'Requested',
    value: stillWaiting ? `${at} · waiting ${formatHandoffDuration(waited)}` : at,
  });
  if (m.taken_over_at) {
    const via = m.takeover_via === 'response' ? 'answered without the view' : 'in the live view';
    timings.push({
      key: 'taken_over',
      label: 'Taken over',
      value: waited === undefined ? via : `after ${formatHandoffDuration(waited)} (${via})`,
    });
    const person = m.person_secs ?? secondsBetween(m.taken_over_at, m.finished_at ?? nowIso);
    if (person !== undefined) {
      timings.push({
        key: 'person',
        label: "Person's time",
        value: m.finished_at
          ? formatHandoffDuration(person)
          : `${formatHandoffDuration(person)} so far`,
      });
    }
  }
  if (m.finished_at) {
    const total = secondsBetween(m.challenge_raised_at, m.finished_at);
    const completed =
      m.completed === true
        ? ' · flow completed'
        : m.completed === false
          ? ' · flow not completed'
          : '';
    timings.push({
      key: 'finished',
      label: 'Finished',
      value: `${handoffOutcomeLabel(m.outcome)}${total === undefined ? '' : ` after ${formatHandoffDuration(total)}`}${completed}`,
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
    return 'The daemon refused the answer: sign in to the WebUI as the person and try again.';
  }
  return error instanceof Error && error.message
    ? `Could not send the answer: ${error.message}`
    : 'Could not send the answer.';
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
