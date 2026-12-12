/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Electron GUI's credential for the daemon's data endpoints (SDS5,
 * `specs/Sensitive-Data-Sources.md` § "Daemon authentication as implemented").
 *
 * The daemon's data endpoints (`/api/v1/chat-history/*`,
 * `/api/v1/account-limits/*`, and the reads of `/api/v1/credentials/*` and of
 * the fleet balance, `/api/v1/fleet/balance` and `/api/v1/fleet/events`)
 * refuse callers that present no credential, even on loopback. The GUI obtains
 * a token over IPC: the main process runs `ah webui --gui-token`, whose
 * control-socket request the daemon answers only for an attested, unsandboxed
 * Agent Harbor process, and reads `{"url": …, "token": …}` from the child's
 * stdout pipe. The token is then added as `Authorization: AhUiToken …` to the
 * window's requests to the daemon's data endpoints
 * (`session.webRequest.onBeforeSendHeaders`), so it never enters the renderer,
 * where page script could read it.
 *
 * This module has no `electron` import, so it is unit-tested directly
 * (`__tests__/daemon-ui-token.test.ts`). The token is never logged.
 */

import { execFile } from 'child_process';

/** The credential the daemon handed the GUI. */
export interface GuiCredential {
  /** The daemon's base URL, ending with `/`. */
  url: string;
  /** The `AhUiToken` secret. Never log it. */
  token: string;
}

/**
 * Path prefixes of the daemon routes that take the GUI token: its data
 * endpoints, mirroring `ah_rest_server::data_auth::data_endpoint_sources`
 * (`/api/v1/account-limits` covers the account limits dashboard's list,
 * per-account reads and SSE stream, `specs/Account-Limits-Dashboard.md`
 * § Electron app; without it the desktop app's window would show the
 * dashboard's sign-in notice), and (SDS6) its human-UI-only step-up and
 * audit routes, mirroring `ah_rest_server::data_auth::is_human_ui_route`.
 * The token is attached to these requests only.
 */
export const DATA_ENDPOINT_PATH_PREFIXES = [
  '/api/v1/chat-history',
  '/api/v1/account-limits',
  '/api/v1/auth/step-up',
  '/api/v1/audit/data-sources',
];

/**
 * Path prefixes whose `GET` and `HEAD` requests only are data endpoints,
 * mirroring the read-only trees of `data_endpoint_sources`. The Credentials
 * page's reads of `/api/v1/credentials` serve the `account-limits` source
 * (Account-Limits-Dashboard AL7); its actions (`POST`, `DELETE`) are not data
 * endpoints, so they are sent as before. The fleet balance
 * (`/api/v1/fleet/balance` and its event stream `/api/v1/fleet/events`,
 * FBAL-M2) names the fleet's accounts and their verdicts, so its reads serve
 * the same source; without the token the fleet pulse reads `401` and shows
 * the balance as unavailable. Each prefix matches the path itself or a path
 * under it, as the server's `under` does; the rest of `/api/v1/fleet` is not a
 * data endpoint.
 */
export const READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES = [
  '/api/v1/credentials',
  '/api/v1/fleet/balance',
  '/api/v1/fleet/events',
];

/**
 * Path prefixes where the GUI token is the **person's** credential, beyond the
 * data endpoints: the daemon's notification surface. A request only the person
 * may answer (a browser handoff, `specs/Browser-Automation/Browser-Command.md`
 * § "Who can answer") is answered, and its live-page link read, only with the
 * person's UI credential, mirroring
 * `ah_rest_server::notification_routes::inject_person_credential`. Ordinary
 * notifications need no credential; the token changes nothing for them.
 */
export const PERSON_ANSWER_PATH_PREFIXES = ['/api/v1/notifications'];

/**
 * The connector proposal tree. Only its decision `POST`s
 * (`/api/v1/proposals/{id}/approve` and `…/reject`) take the GUI token: on a
 * single-user daemon the person's UI credential decides a proposal as the
 * local owner (operator decision Q, `specs/Department-SaaS-Connectors.md`
 * § Approval Proposals). The reads and the gateway's `POST /api/v1/proposals`
 * need no credential and are sent as before.
 */
export const PROPOSAL_DECISION_PATH_PREFIX = '/api/v1/proposals';

/** Whether a `method` request to `pathname` decides a connector proposal. */
function isProposalDecision(pathname: string, method: string | undefined): boolean {
  if ((method ?? '').toUpperCase() !== 'POST') return false;
  if (!pathname.startsWith(`${PROPOSAL_DECISION_PATH_PREFIX}/`)) return false;
  const segments = pathname.slice(PROPOSAL_DECISION_PATH_PREFIX.length + 1).split('/');
  return (
    segments.length === 2 &&
    segments[0] !== '' &&
    (segments[1] === 'approve' || segments[1] === 'reject')
  );
}

/** Whether `method` is a read (`GET`, `HEAD`), as the daemon classifies it. */
function isReadMethod(method: string | undefined): boolean {
  const upper = (method ?? '').toUpperCase();
  return upper === 'GET' || upper === 'HEAD';
}

function underPrefix(pathname: string, prefix: string): boolean {
  return pathname === prefix || pathname.startsWith(`${prefix}/`);
}

/** The `Authorization` scheme of the GUI token. */
export const UI_TOKEN_SCHEME = 'AhUiToken';

function isLoopbackHost(hostname: string): boolean {
  const host = hostname.toLowerCase();
  return host === '127.0.0.1' || host === 'localhost' || host === '[::1]' || host === '::1';
}

/**
 * Parse the output of `ah webui --gui-token`: one JSON line with a loopback
 * `http` URL and a non-empty token. Throws (without echoing the output, which
 * holds the token) when it is anything else.
 */
export function parseGuiTokenOutput(stdout: string): GuiCredential {
  const line = stdout
    .split(/\r?\n/)
    .map(entry => entry.trim())
    .filter(entry => entry.startsWith('{'))
    .pop();
  if (!line) {
    throw new Error('`ah webui --gui-token` printed no credential');
  }
  let parsed: unknown;
  try {
    parsed = JSON.parse(line);
  } catch {
    throw new Error('`ah webui --gui-token` printed malformed JSON');
  }
  const record = parsed as { url?: unknown; token?: unknown };
  if (typeof record.url !== 'string' || typeof record.token !== 'string' || !record.token) {
    throw new Error('`ah webui --gui-token` printed no url or token');
  }
  let url: URL;
  try {
    url = new URL(record.url);
  } catch {
    throw new Error('`ah webui --gui-token` printed an invalid url');
  }
  if (url.protocol !== 'http:' || !isLoopbackHost(url.hostname)) {
    throw new Error('the daemon URL for the GUI token is not a loopback http URL');
  }
  return { url: url.href.endsWith('/') ? url.href : `${url.href}/`, token: record.token };
}

/** The Electron integration tests' seam: see {@link guiTokenWithWebuiUrlEnabled}. */
export const GUI_TOKEN_WITH_WEBUI_URL_ENV = 'AH_GUI_TOKEN_WITH_WEBUI_URL';

/**
 * Whether the window loaded from a `WEBUI_URL` override obtains the GUI token
 * as in production (`AH_GUI_TOKEN_WITH_WEBUI_URL=1`), so an Electron test
 * against the mock server can see which requests carry it.
 *
 * Never in a packaged build: `WEBUI_URL` can name any page, and the token
 * would then sign that page's requests to the daemon's data endpoints (the
 * header is added to the window's requests by destination, whoever wrote the
 * page that sends them). Only an unpackaged (development or test) build
 * honours the seam.
 */
export function guiTokenWithWebuiUrlEnabled(
  env: Readonly<Record<string, string | undefined>>,
  isPackaged: boolean,
): boolean {
  return !isPackaged && env[GUI_TOKEN_WITH_WEBUI_URL_ENV] === '1';
}

/** Runs a command and resolves with its stdout. Injectable for tests. */
export type CommandRunner = (program: string, args: string[]) => Promise<string>;

const defaultRunner: CommandRunner = (program, args) =>
  new Promise((resolve, reject) => {
    execFile(
      program,
      args,
      { encoding: 'utf8', maxBuffer: 64 * 1024, timeout: 120_000, windowsHide: true },
      (error, stdout) => {
        if (error) {
          // The error carries the command and exit status, not the output.
          reject(new Error(`\`ah webui --gui-token\` failed: ${error.message}`));
          return;
        }
        resolve(stdout);
      },
    );
  });

/** Obtain the GUI's daemon credential through `ah webui --gui-token`. */
export async function obtainGuiCredential(
  ahBinary: string,
  run: CommandRunner = defaultRunner,
): Promise<GuiCredential> {
  const stdout = await run(ahBinary, ['webui', '--host', '127.0.0.1', '--gui-token']);
  return parseGuiTokenOutput(stdout);
}

/** The subset of Electron's `WebRequest` this module uses. */
export interface HeaderHook {
  onBeforeSendHeaders(
    filter: { urls: string[] },
    listener: (
      details: {
        url: string;
        method?: string;
        requestHeaders: Record<string, string>;
        webContentsId?: number;
      },
      callback: (response: { requestHeaders: Record<string, string> }) => void,
    ) => void,
  ): void;
}

/** The URL patterns of the daemon's data endpoints under `credential.url`. */
export function dataEndpointPatterns(credential: GuiCredential): string[] {
  const origin = new URL(credential.url).origin;
  return [
    ...DATA_ENDPOINT_PATH_PREFIXES,
    ...READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES,
    ...PERSON_ANSWER_PATH_PREFIXES,
    PROPOSAL_DECISION_PATH_PREFIX,
  ].map(prefix => `${origin}${prefix}*`);
}

/**
 * Whether a `method` request to `requestUrl` is one of the daemon's data
 * endpoints. `method` matters only for the read-only trees, whose requests
 * other than `GET` and `HEAD` (or of no known method) are not.
 */
export function isDataEndpointRequest(
  credential: GuiCredential,
  requestUrl: string,
  method?: string,
): boolean {
  let url: URL;
  try {
    url = new URL(requestUrl);
  } catch {
    return false;
  }
  if (url.origin !== new URL(credential.url).origin) {
    return false;
  }
  const { pathname } = url;
  return (
    DATA_ENDPOINT_PATH_PREFIXES.some(prefix => underPrefix(pathname, prefix)) ||
    PERSON_ANSWER_PATH_PREFIXES.some(prefix => underPrefix(pathname, prefix)) ||
    isProposalDecision(pathname, method) ||
    (isReadMethod(method) &&
      READ_ONLY_DATA_ENDPOINT_PATH_PREFIXES.some(prefix => underPrefix(pathname, prefix)))
  );
}

/**
 * Attach the GUI token to the requests that the GUI's window (the web contents
 * whose id is `webContentsId`) sends to the daemon's data endpoints. A request
 * that already carries `Authorization` keeps it.
 *
 * The listener belongs to the whole Electron session, which other web contents
 * can share: the browser-automation windows, which load third-party sites, run
 * in the default session when their profile is the app's own. So the token is
 * added only for the GUI's window, and a page elsewhere in the session that
 * requests a data endpoint is not signed in by it. Installing again replaces
 * the previous listener (Electron keeps one per session), which is how a
 * restarted daemon's new token takes over.
 */
export function installDaemonAuthorization(
  hook: HeaderHook,
  credential: GuiCredential,
  webContentsId: number,
): void {
  hook.onBeforeSendHeaders({ urls: dataEndpointPatterns(credential) }, (details, callback) => {
    const requestHeaders = { ...details.requestHeaders };
    const hasAuthorization = Object.keys(requestHeaders).some(
      name => name.toLowerCase() === 'authorization',
    );
    if (
      !hasAuthorization &&
      details.webContentsId === webContentsId &&
      isDataEndpointRequest(credential, details.url, details.method)
    ) {
      requestHeaders.Authorization = `${UI_TOKEN_SCHEME} ${credential.token}`;
    }
    callback({ requestHeaders });
  });
}
