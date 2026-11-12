/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * A stand-in for the two platform surfaces a sign-in with vault sync touches:
 * the RFC 8628 device-authorization endpoints and the zero-knowledge vault
 * relay's object store.
 *
 * Why a stand-in: the real ones live in the commercial platform workspace
 * behind Postgres and platform auth, and the real device grant needs a human
 * at a browser. This is the TypeScript twin of the Rust suites' stand-ins
 * (`device_grant_routes` in `crates/ah-cli/tests/onboard_wizard_e2e.rs`,
 * `crates/ah-cli/tests/common/mock_vault_relay.rs`) and keeps their contract:
 *
 * - `POST /api/v1/auth/device/code` issues a grant; `POST
 *   /api/v1/auth/device/token` approves it on the first poll, with an access
 *   token whose claims name the account (so the wizard can say who signed in);
 * - `PUT|GET /api/v1/vault/objects/{id}` and `GET /api/v1/vault/objects` store
 *   opaque ciphertext with the relay's optimistic concurrency (a new object is
 *   version 1, a replacement `stored + 1`, anything else `409`);
 * - `GET /api/v1/llm-proxy/registration` answers `404` (no LLM proxy host);
 * - every vault request needs a bearer token.
 *
 * The relay never decrypts anything, so a blind store is a faithful stand-in:
 * the objects it holds are sealed and opened by the real `ah` code on both
 * devices. Anything else is answered `404`, which the sign-in and the fleet
 * reconciliation treat as an unreachable feature, not a failure.
 */

import { createServer, type IncomingMessage, type Server, type ServerResponse } from 'http';

export interface VaultRelayStandIn {
  /** `http://127.0.0.1:<port>`: the server URL both devices use. */
  url: string;
  /** The account the issued access token names. */
  account: string;
  /** The user code the grant shows. */
  userCode: string;
  /** Stored object ids and versions, as the relay holds them. */
  objects: () => Map<string, { version: number; ciphertext: string }>;
  close: () => Promise<void>;
}

/** An access token shaped like the platform's: `header.<claims>.signature`. */
function accessToken(account: string): string {
  const claims = Buffer.from(JSON.stringify({ email: account, sub: 'user-1' })).toString(
    'base64url',
  );
  return `header.${claims}.signature`;
}

function send(res: ServerResponse, status: number, body: unknown): void {
  res.statusCode = status;
  res.setHeader('content-type', 'application/json');
  res.end(JSON.stringify(body));
}

async function readBody(req: IncomingMessage): Promise<string> {
  let body = '';
  for await (const chunk of req) body += chunk;
  return body;
}

export async function startVaultRelayStandIn(
  account = 'alice@example.com',
  userCode = 'LOGN-1RST',
): Promise<VaultRelayStandIn> {
  const objects = new Map<string, { version: number; ciphertext: string }>();

  const server: Server = createServer(async (req, res) => {
    try {
      const url = new URL(req.url ?? '/', 'http://stand-in');
      const path = url.pathname;
      const body = await readBody(req);

      if (req.method === 'POST' && path === '/api/v1/auth/device/code') {
        return send(res, 200, {
          device_code: 'login-first-gui-device-code',
          user_code: userCode,
          verification_uri: 'https://example.test/activate',
          expires_in: 600,
          interval: 0,
        });
      }
      if (req.method === 'POST' && path === '/api/v1/auth/device/token') {
        return send(res, 200, {
          access_token: accessToken(account),
          refresh_token: 'login-first-gui-refresh-token',
          token_type: 'Bearer',
          expires_in: 3600,
        });
      }

      const isVault =
        path.startsWith('/api/v1/vault/') || path === '/api/v1/llm-proxy/registration';
      if (isVault && !(req.headers.authorization ?? '').startsWith('Bearer ')) {
        return send(res, 401, { error: 'missing bearer' });
      }
      if (req.method === 'GET' && path === '/api/v1/llm-proxy/registration') {
        return send(res, 404, { error: 'not_found' });
      }
      if (req.method === 'GET' && path === '/api/v1/vault/objects') {
        return send(res, 200, {
          objects: [...objects].map(([objectId, o]) => ({ objectId, version: o.version })),
        });
      }
      const objectMatch = /^\/api\/v1\/vault\/objects\/([^/]+)$/.exec(path);
      if (objectMatch) {
        const id = decodeURIComponent(objectMatch[1]);
        if (req.method === 'GET') {
          const stored = objects.get(id);
          return stored
            ? send(res, 200, {
                objectId: id,
                version: stored.version,
                ciphertext: stored.ciphertext,
              })
            : send(res, 404, { error: 'not found' });
        }
        if (req.method === 'PUT') {
          const parsed = JSON.parse(body || '{}') as { ciphertext?: string; version?: number };
          if (!parsed.ciphertext || !parsed.version || parsed.version < 1) {
            return send(res, 400, { error: 'bad request' });
          }
          const expected = (objects.get(id)?.version ?? 0) + 1;
          if (parsed.version !== expected) {
            return send(res, 409, {
              detail: `stale version: expected ${expected}, got ${parsed.version}`,
            });
          }
          objects.set(id, { version: parsed.version, ciphertext: parsed.ciphertext });
          return send(res, 200, { objectId: id, version: parsed.version });
        }
      }
      return send(res, 404, { error: 'not served by the stand-in' });
    } catch (error) {
      return send(res, 500, { error: String(error) });
    }
  });

  await new Promise<void>(resolve => server.listen(0, '127.0.0.1', resolve));
  const address = server.address();
  const port = typeof address === 'object' && address ? address.port : 0;
  return {
    url: `http://127.0.0.1:${port}`,
    account,
    userCode,
    objects: () => objects,
    close: () =>
      new Promise<void>(resolve => {
        server.closeAllConnections?.();
        server.close(() => resolve());
      }),
  };
}
