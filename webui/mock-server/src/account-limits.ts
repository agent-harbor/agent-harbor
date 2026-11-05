/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Account limits routes of the Electron integration tests' mock server
 * (`specs/Account-Limits-Dashboard.md` § Electron app, milestone AL21).
 *
 * Why a fixture instead of the real handler: the Electron tests check what
 * the desktop app does (its menu opens the dashboard, its main process adds
 * the GUI token to the window's data requests and to no other window's), not
 * how the daemon authorizes them. The real handler, its store and its
 * data-auth gate are tested by the Rust tests and by the WebUI e2e suite
 * against the Rust mock server (`crates/ah-rest-server/src/mock_account_limits.rs`).
 * So this server answers the two reads the dashboard makes with fixed,
 * invented accounts, and records each request's `Authorization` header so a
 * test can tell which requests carried the token.
 *
 * Routes:
 * - `GET /api/v1/account-limits`: the fixture list;
 * - `GET /api/v1/account-limits/events`: an SSE stream that sends the list as
 *   a `snapshot` and stays open;
 * - `GET /__mock__/account-limits/requests`: the recorded requests, oldest
 *   first; `DELETE` clears them.
 * - `POST /__mock__/account-limits/events` (AL41): sends the body's
 *   `{event, data}` to every open stream, as the daemon's relay does when the
 *   hub is lost or back (`view`, then a fresh `snapshot`) or another device's
 *   reading arrives (`window_updated`), so a test can script the events the
 *   app's notifications follow. It answers how many streams it reached.
 */

import type * as http from 'node:http';

/** The open `GET /api/v1/account-limits/events` streams, for the scripted events (AL41). */
const openStreams = new Set<http.ServerResponse>();

/** The longest scripted event body the control route reads. */
const MAX_SCRIPTED_EVENT_BYTES = 1024 * 1024;

/** The SSE frame of one event; `data` is one line of JSON. */
function sseFrame(event: string, data: unknown): string {
  return `event: ${event}\ndata: ${JSON.stringify(data)}\n\n`;
}

/** `POST /__mock__/account-limits/events`: send `{event, data}` to every open stream. */
function scriptEvent(req: http.IncomingMessage, res: http.ServerResponse): void {
  let body = '';
  let tooLarge = false;
  req.on('data', (chunk: Buffer) => {
    body += chunk.toString();
    if (body.length > MAX_SCRIPTED_EVENT_BYTES) tooLarge = true;
  });
  req.on('end', () => {
    let parsed: { event?: unknown; data?: unknown };
    try {
      parsed = tooLarge ? {} : (JSON.parse(body) as { event?: unknown; data?: unknown });
    } catch {
      parsed = {};
    }
    // An event name is one SSE field value: no line break may end it early.
    if (typeof parsed.event !== 'string' || !/^[a-z_]+$/.test(parsed.event)) {
      res.writeHead(400, { 'Content-Type': 'application/json' });
      res.end(JSON.stringify({ error: 'expected {"event": "<name>", "data": <json>}' }));
      return;
    }
    const frame = sseFrame(parsed.event, parsed.data ?? null);
    for (const stream of openStreams) stream.write(frame);
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ delivered: openStreams.size }));
  });
}

/** One recorded request to `/api/v1/account-limits*`. */
export interface RecordedAccountLimitsRequest {
  method: string;
  path: string;
  /** The `Authorization` header as received, `null` when absent. */
  authorization: string | null;
  /** The `X-AH-Test-Probe` header, which a test sets to tell its requests apart. */
  probe: string | null;
  at_ms: number;
}

const MAX_RECORDED = 500;
const recorded: RecordedAccountLimitsRequest[] = [];

/**
 * The fixture accounts: invented names, one Claude account at 73 % of its
 * 5-hour window, one Codex account limited on its weekly window.
 */
export function fixtureAccountLimitsList(nowMs: number): unknown {
  const window = (
    kind: string,
    usedPercent: number,
    status: string,
    resetInMs: number,
    windowSeconds: number,
  ) => ({
    window_kind: kind,
    scope: '',
    label: null,
    used_percent: usedPercent,
    used: null,
    limit_value: null,
    unit: null,
    status,
    reset_at_ms: nowMs + resetInMs,
    window_seconds: windowSeconds,
    observed_at_ms: nowMs - 60_000,
    freshness: 'fresh',
    source: 'provider_api',
    source_detail: null,
    device_id: 'al21-fixture-device',
  });
  const account = (
    agent: string,
    name: string,
    provider: string,
    availability: unknown,
    windows: unknown[],
  ) => ({
    account_id: `${agent}:${name}`,
    agent,
    name,
    limit_provider: provider,
    plan_tier: null,
    signed_in: 'signed_in',
    availability,
    windows,
    credentials: [],
    collectors: [],
    no_limit_source: false,
  });
  return {
    now_ms: nowMs,
    accounts: [
      account(
        'claude',
        'al21-work',
        'anthropic',
        { state: 'now', available_at_ms: null, reason: null, stale: false },
        [
          window('rolling_5h', 73, 'ok', 2 * 3_600_000, 5 * 3_600),
          window('weekly', 41, 'ok', 3 * 86_400_000, 7 * 86_400),
        ],
      ),
      account(
        'codex',
        'al21-side',
        'openai-chatgpt',
        { state: 'at', available_at_ms: nowMs + 86_400_000, reason: null, stale: false },
        [window('weekly', 100, 'limited', 86_400_000, 7 * 86_400)],
      ),
    ],
  };
}

function header(req: http.IncomingMessage, name: string): string | null {
  const value = req.headers[name];
  if (Array.isArray(value)) return value.join(', ');
  return value ?? null;
}

/**
 * Answer an account limits route. Returns false for any other path, which
 * the caller then handles.
 */
export function handleAccountLimitsRoute(
  req: http.IncomingMessage,
  res: http.ServerResponse,
  pathname: string,
): boolean {
  if (pathname === '/__mock__/account-limits/requests') {
    if (req.method === 'DELETE') recorded.length = 0;
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify({ requests: recorded }));
    return true;
  }

  if (pathname === '/__mock__/account-limits/events' && req.method === 'POST') {
    scriptEvent(req, res);
    return true;
  }

  if (pathname !== '/api/v1/account-limits' && !pathname.startsWith('/api/v1/account-limits/')) {
    return false;
  }

  recorded.push({
    method: req.method ?? 'GET',
    path: pathname,
    authorization: header(req, 'authorization'),
    probe: header(req, 'x-ah-test-probe'),
    at_ms: Date.now(),
  });
  if (recorded.length > MAX_RECORDED) recorded.splice(0, recorded.length - MAX_RECORDED);

  if (pathname === '/api/v1/account-limits' && req.method === 'GET') {
    res.writeHead(200, { 'Content-Type': 'application/json' });
    res.end(JSON.stringify(fixtureAccountLimitsList(Date.now())));
    return true;
  }

  if (pathname === '/api/v1/account-limits/events' && req.method === 'GET') {
    res.writeHead(200, {
      'Content-Type': 'text/event-stream',
      'Cache-Control': 'no-cache',
      Connection: 'keep-alive',
    });
    res.write(sseFrame('snapshot', fixtureAccountLimitsList(Date.now())));
    openStreams.add(res);
    // A comment line every 15 s keeps the connection open, as the daemon's
    // keep-alive does.
    const keepAlive = setInterval(() => res.write(': keep-alive\n\n'), 15_000);
    req.on('close', () => {
      clearInterval(keepAlive);
      openStreams.delete(res);
    });
    return true;
  }

  res.writeHead(404, { 'Content-Type': 'application/json' });
  res.end(JSON.stringify({ error: 'Not Found', path: pathname }));
  return true;
}
