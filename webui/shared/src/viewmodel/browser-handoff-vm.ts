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

/** The measurements a handoff carries (`payload.extras.handoff`); partial. */
export interface HandoffMeasurements {
  site?: string;
  page_url?: string;
  profile?: string;
  kind?: string;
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

  /** Replace the set from an unfiltered notification list. */
  setNotifications(rows: RoutedNotification[]): void {
    this._handoffs = rows
      .filter(isBrowserHandoff)
      .sort((a, b) => (b.created_at ?? '').localeCompare(a.created_at ?? ''));
    // Forget the state of handoffs that left the set.
    const live = new Set(this._handoffs.map(h => h.id));
    for (const id of [...this._states.keys()]) {
      if (!live.has(id)) {
        this._states.delete(id);
        this._errors.delete(id);
      }
    }
  }

  /** Re-read the set through the injected fetcher. */
  async refresh(): Promise<void> {
    if (!this.config.fetchNotifications) return;
    this.setNotifications(await this.config.fetchNotifications());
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
