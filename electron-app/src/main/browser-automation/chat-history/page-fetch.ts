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
 * The endpoints rate-limit bursts (ChatGPT answered 40% of a burst of
 * conversation reads with HTTP 429 at 8 concurrent requests), so requests run
 * with bounded concurrency and are retried with backoff, honouring
 * `Retry-After` (https://www.rfc-editor.org/rfc/rfc9110#field.retry-after).
 *
 * {@link pageFetchTexts} runs inside the page (it is passed to Playwright's
 * `frame.evaluate`), so it must stay self-contained.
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
  /** HTTP status of the last attempt (0 when the request never completed). */
  status: number;
  /** Response body, present when the last attempt returned 2xx. */
  text?: string;
  error?: string;
}

export interface PageFetchArgs {
  requests: PageFetchRequest[];
  /** Requests in flight at once. */
  concurrency: number;
  /** Attempts per request, retries included. */
  maxAttempts: number;
  /** Per-attempt timeout. */
  timeoutMs: number;
  /**
   * Add ChatGPT's bearer token (read in the page from `/api/auth/session`)
   * to every request, keeping the token inside the page.
   */
  chatgptAuth?: boolean;
}

/** Fetch `requests` from inside the page; see the module comment. */
export async function pageFetchTexts(args: PageFetchArgs): Promise<PageFetchResult[]> {
  const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));
  const retryable = (status: number) => status === 0 || status === 429 || status >= 500;

  const authHeaders: Record<string, string> = {};
  if (args.chatgptAuth) {
    // The session endpoint answers with an HTML challenge page while a
    // Cloudflare check is still running; wait for JSON.
    for (let attempt = 0; attempt < 15; attempt++) {
      try {
        const resp = await fetch('/api/auth/session', { credentials: 'include' });
        if ((resp.headers.get('content-type') ?? '').includes('json')) {
          const session = (await resp.json()) as { accessToken?: string };
          if (session.accessToken) authHeaders.Authorization = `Bearer ${session.accessToken}`;
          break;
        }
      } catch {
        /* retry */
      }
      await sleep(2000);
    }
  }

  const fetchOne = async (req: PageFetchRequest): Promise<PageFetchResult> => {
    let status = 0;
    let error: string | undefined;
    for (let attempt = 1; attempt <= args.maxAttempts; attempt++) {
      let retryAfterMs: number | undefined;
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
          signal: AbortSignal.timeout(args.timeoutMs),
        });
        status = resp.status;
        if (resp.ok) return { key: req.key, status, text: await resp.text() };
        error = `HTTP ${status}`;
        const retryAfter = resp.headers.get('retry-after');
        if (retryAfter) {
          const seconds = Number(retryAfter);
          const date = Date.parse(retryAfter);
          retryAfterMs = Number.isFinite(seconds)
            ? seconds * 1000
            : Number.isFinite(date)
              ? date - Date.now()
              : undefined;
        }
      } catch (e) {
        status = 0;
        error = e instanceof Error ? e.message : String(e);
      }
      if (!retryable(status) || attempt === args.maxAttempts) break;
      const backoff = Math.min(30000, 1000 * 2 ** (attempt - 1)) + Math.floor(Math.random() * 500);
      await sleep(Math.min(60000, Math.max(backoff, retryAfterMs ?? 0)));
    }
    return { key: req.key, status, error };
  };

  const results: PageFetchResult[] = new Array(args.requests.length);
  let next = 0;
  const worker = async () => {
    while (next < args.requests.length) {
      const i = next++;
      results[i] = await fetchOne(args.requests[i]);
    }
  };
  await Promise.all(
    Array.from({ length: Math.max(1, Math.min(args.concurrency, args.requests.length)) }, worker),
  );
  return results;
}
