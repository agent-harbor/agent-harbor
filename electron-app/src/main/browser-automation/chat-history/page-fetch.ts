/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Same-origin fetches made from inside a signed-in provider page, for the
 * chat-history backfill.
 *
 * The provider web apps load conversations from their own JSON endpoints with
 * the page's cookies; the backfill does the same, from the page, so no
 * credential ever leaves the browser. Response bodies are returned as text,
 * exactly as served, so they can be stored verbatim as the conversation's
 * source capture and parsed in Node.
 *
 * Requests are paced, because the providers throttle bursts: ChatGPT answered
 * bursts of conversation reads with HTTP 429 and then 403. One request is in
 * flight at a time, two requests start at least the spacing apart, and a
 * refused request is retried after `max(Retry-After, exponential backoff)`
 * (`Retry-After` per https://www.rfc-editor.org/rfc/rfc9110#field.retry-after).
 * When the provider keeps refusing, the batch stops with a
 * {@link ThrottleStop} instead of sending more. The rules are specified in
 * `specs/Encrypted-Chat-History-Database.md` §6.6.
 *
 * {@link pageFetchTexts} runs inside the page (it is passed to Playwright's
 * `frame.evaluate`), so it must stay self-contained. A sweep makes many such
 * calls; the queue state ({@link PacingState}) is carried between them by the
 * Node side (`PacedQueue` in `backfill.ts`), so the spacing and "a 429 was
 * seen" hold across calls.
 */

/** One request for {@link pageFetchTexts}. */
export interface PageFetchRequest {
  /** Caller's key, echoed in the result. */
  key: string;
  /** Same-origin path, e.g. `/backend-api/conversation/<id>`. */
  url: string;
  method?: 'GET' | 'POST';
  /** JSON request body (sent with `Content-Type: application/json`). */
  jsonBody?: string;
  headers?: Record<string, string>;
}

/** The outcome of one request. */
export interface PageFetchResult {
  key: string;
  /** HTTP status of the last attempt (0 when the request never completed or was never sent). */
  status: number;
  /** Response body, present when the last attempt returned 2xx. */
  text?: string;
  error?: string;
}

/** Pacing and retry settings (§6.6 "Pacing"). Only the spacing is user-configurable. */
export interface PacingConfig {
  /** Least time between the starts of two requests. */
  spacingMs: number;
  /** Random extra spacing, as a fraction of `spacingMs` (0.5: up to 50 % more). */
  spacingJitter: number;
  /** Attempts per request, retries included. */
  maxAttempts: number;
  /** Wait before the first retry; doubled per retry. */
  backoffBaseMs: number;
  /** Longest computed backoff. */
  backoffCapMs: number;
  /** Random extra wait before a retry, up to this much. */
  retryJitterMs: number;
  /** A `Retry-After` above this ends the batch as a throttle stop instead of being slept. */
  retryAfterCeilingSecs: number;
  /** Per-attempt timeout. */
  timeoutMs: number;
}

/** Queue state carried across {@link pageFetchTexts} calls of one sweep. */
export interface PacingState {
  /** `Date.now()` at the start of the sweep's last request; 0 before the first. */
  lastStartMs: number;
  /** The sweep has seen an HTTP 429, so a 403 is a throttle stop. */
  saw429: boolean;
}

/** Why a batch stopped sending requests to the provider (§6.6 "Throttle stop"). */
export interface ThrottleStop {
  /** Status of the refused request (429, or 403 after a 429; 503 with a long `Retry-After`). */
  status: number;
  /** The provider's `Retry-After`, or the wait that did not fit the time budget. */
  retryAfterSecs?: number;
}

export interface PageFetchArgs {
  requests: PageFetchRequest[];
  pacing: PacingConfig;
  state: PacingState;
  /**
   * `Date.now()` value after which no wait may end: a request or retry that
   * would start later is not sent, so the batch returns before the RPC's
   * timeout. Absent: no budget.
   */
  deadlineMs?: number;
  /**
   * Add ChatGPT's bearer token (read in the page from `/api/auth/session`)
   * to every request, keeping the token inside the page. Without a token no
   * request is sent: each fails with status 0 and {@link NO_SESSION_TOKEN}.
   */
  chatgptAuth?: boolean;
}

export interface PageFetchBatch {
  /** One entry per request that was sent (or failed without a token), in request order. Requests not attempted are absent. */
  results: PageFetchResult[];
  /** The queue state to pass into the next call. */
  state: PacingState;
  /** Set when the batch stopped because the provider throttles the account. */
  throttleStop?: ThrottleStop;
  /** Set when the batch stopped because the next request would not finish before the deadline. */
  outOfTime?: boolean;
  /** ChatGPT only: the signed-in account's email from the session endpoint. */
  sessionEmail?: string;
  /**
   * ChatGPT only: the signed-in user's id (`user.id`) from the session
   * endpoint, read also when the session JSON carries an `error` (a token
   * refresh failure still names its account, `specs/Chat-History-Sync-State.md`
   * §4.1.2). The caller validates its shape.
   */
  sessionUserId?: string;
  /** ChatGPT only: the session endpoint answered with JSON. */
  sessionAnswered?: boolean;
  /** ChatGPT only: that JSON has a `user` object (a signed-out session has none). */
  sessionHasUser?: boolean;
}

/** The error of a ChatGPT request not sent because no bearer token could be read. */
export const NO_SESSION_TOKEN = 'no session token';

/** Fetch `args.requests` from inside the page, one at a time; see the module comment. */
export async function pageFetchTexts(args: PageFetchArgs): Promise<PageFetchBatch> {
  const { pacing } = args;
  const state: PacingState = { ...args.state };
  const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, Math.max(0, ms)));
  const retryable = (status: number) => status === 0 || status === 429 || status >= 500;
  const fitsBudget = (waitMs: number) =>
    args.deadlineMs === undefined || Date.now() + waitMs <= args.deadlineMs;
  /** Wait until the spacing since the last start has passed; false when that would cross the deadline. */
  const pace = async (): Promise<boolean> => {
    const gap = pacing.spacingMs * (1 + Math.random() * pacing.spacingJitter);
    const wait = state.lastStartMs > 0 ? state.lastStartMs + gap - Date.now() : 0;
    if (!fitsBudget(Math.max(0, wait))) return false;
    await sleep(wait);
    state.lastStartMs = Date.now();
    return true;
  };
  /** RFC 9110 §10.2.3: delta-seconds or an HTTP-date; undefined when absent or unparsable. */
  const retryAfterSecs = (raw: string | null): number | undefined => {
    if (!raw) return undefined;
    // Clamped, so an absurd value still serializes as an integer the CLI
    // reads (it is far above the ceiling, so it is a throttle stop anyway).
    const clamp = (secs: number) => Math.min(Math.max(0, secs), 2 ** 32);
    const trimmed = raw.trim();
    if (/^\d+$/.test(trimmed)) return clamp(Number(trimmed));
    const date = Date.parse(trimmed);
    return Number.isFinite(date) ? clamp(Math.ceil((date - Date.now()) / 1000)) : undefined;
  };

  const out: PageFetchBatch = { results: [], state };
  const authHeaders: Record<string, string> = {};
  if (args.chatgptAuth) {
    // Cached in the page for a few minutes, so a sweep of many short calls
    // does not read the session once per call. It stays in the page.
    const cacheKey = '__ahBackfillChatGptSession';
    const holder = window as unknown as Record<
      string,
      { token?: string; email?: string; userId?: string; hasUser: boolean; at: number } | undefined
    >;
    let session = holder[cacheKey];
    if (!session || Date.now() - session.at > 5 * 60_000) {
      session = undefined;
      // The session endpoint answers with an HTML challenge page while a
      // Cloudflare check is still running; wait for JSON.
      for (let attempt = 0; attempt < 15 && !session; attempt++) {
        if (attempt > 0) await sleep(2000);
        if (!(await pace())) {
          out.outOfTime = true;
          return out;
        }
        try {
          const resp = await fetch('/api/auth/session', { credentials: 'include' });
          if ((resp.headers.get('content-type') ?? '').includes('json')) {
            const body = (await resp.json()) as {
              accessToken?: string;
              user?: { email?: string; id?: string } | null;
            } | null;
            const user = body?.user && typeof body.user === 'object' ? body.user : undefined;
            session = {
              token: body?.accessToken,
              email: user?.email,
              userId: typeof user?.id === 'string' ? user.id : undefined,
              hasUser: user !== undefined,
              at: Date.now(),
            };
          }
        } catch {
          /* retry */
        }
      }
      if (session?.token) holder[cacheKey] = session;
    }
    out.sessionEmail = session?.email;
    out.sessionUserId = session?.userId;
    out.sessionAnswered = session !== undefined;
    out.sessionHasUser = session?.hasUser;
    if (!session?.token) {
      // Never send a ChatGPT request without the token: it would be answered
      // for a signed-out visitor and could look like a missing conversation.
      // The literal, not {@link NO_SESSION_TOKEN}: this function runs in the
      // page, where module constants do not exist.
      out.results = args.requests.map(r => ({ key: r.key, status: 0, error: 'no session token' }));
      return out;
    }
    authHeaders.Authorization = `Bearer ${session.token}`;
  }

  for (const req of args.requests) {
    let status = 0;
    let error: string | undefined;
    let sent = false;
    let text: string | undefined;
    /** The wait slept before this attempt (a retry), in milliseconds. */
    let retryWaitMs = 0;
    for (let attempt = 1; attempt <= pacing.maxAttempts; attempt++) {
      if (!(await pace())) {
        // A retry of a 429 that no longer fits once the spacing is added is
        // a throttle stop, like one whose backoff does not fit.
        if (status === 429) {
          out.throttleStop = { status, retryAfterSecs: Math.ceil(retryWaitMs / 1000) };
        } else {
          out.outOfTime = true;
        }
        break;
      }
      sent = true;
      let retryAfter: number | undefined;
      try {
        const headers: Record<string, string> = {
          Accept: 'application/json',
          ...authHeaders,
          ...(req.headers ?? {}),
        };
        if (req.jsonBody !== undefined) headers['Content-Type'] = 'application/json';
        const resp = await fetch(req.url, {
          method: req.method ?? 'GET',
          credentials: 'include',
          headers,
          body: req.jsonBody,
          signal: AbortSignal.timeout(pacing.timeoutMs),
        });
        status = resp.status;
        if (resp.ok) {
          text = await resp.text();
          break;
        }
        error = `HTTP ${status}`;
        retryAfter = retryAfterSecs(resp.headers.get('retry-after'));
      } catch (e) {
        status = 0;
        error = e instanceof Error ? e.message : String(e);
      }
      // A 403 once the sweep has seen a 429: ChatGPT turns a throttled
      // burst into 403s, and more requests only prolong it.
      if (status === 403 && state.saw429) {
        out.throttleStop = { status };
        break;
      }
      if (status === 429) state.saw429 = true;
      if (!retryable(status)) break;
      if (retryAfter !== undefined && retryAfter > pacing.retryAfterCeilingSecs) {
        out.throttleStop = { status, retryAfterSecs: retryAfter };
        break;
      }
      if (attempt === pacing.maxAttempts) {
        // Still refused on the last attempt: the account is throttled. A
        // 5xx or a request that never completed is an ordinary failure.
        if (status === 429) out.throttleStop = { status, retryAfterSecs: retryAfter };
        break;
      }
      const backoff = Math.max(
        (retryAfter ?? 0) * 1000,
        Math.min(pacing.backoffCapMs, pacing.backoffBaseMs * 2 ** (attempt - 1)),
      );
      const wait = backoff + Math.floor(Math.random() * pacing.retryJitterMs);
      if (!fitsBudget(wait)) {
        // The wait does not fit this call's time budget. For a refusal by
        // rate limiting that is a throttle stop (the next run continues
        // after it); otherwise the request is simply not retried in time.
        if (status === 429) out.throttleStop = { status, retryAfterSecs: Math.ceil(wait / 1000) };
        else out.outOfTime = true;
        break;
      }
      // The whole queue waits: no other request starts in the meantime.
      retryWaitMs = wait;
      await sleep(wait);
    }
    if (text !== undefined) out.results.push({ key: req.key, status, text });
    else if (sent) out.results.push({ key: req.key, status, error });
    if (out.throttleStop || out.outOfTime) break;
  }
  return out;
}
