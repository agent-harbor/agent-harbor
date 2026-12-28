/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The endpoint's side of voice-endpoint pairing, for the pairing screen's
 * end-to-end test (specs/Voice-Apps.md § Pairing and signed requests, steps
 * 1-3), and a hub of the test's own to pair with.
 *
 * - {@link startPairingHub} runs a `mock_server` (the same `ah-rest-server`
 *   code and pairing routes as a self-hosted hub) with HOME, AH_HOME and
 *   XDG_CONFIG_HOME in a private temporary directory: pairing writes
 *   `voice-endpoints.toml` into the hub's configuration directory, which must
 *   never be the developer's own.
 * - {@link askToPair} is everything the endpoint does before the user types
 *   the code: it makes its Ed25519 key and nonce, asks the hub to pair with a
 *   request signed with that key (step 2: with no id yet, the endpoint signs
 *   as its key), and derives the code it would show. The whole endpoint side
 *   is this one function, so a change to the pairing exchange changes only it.
 * - {@link signedRequestHeaders} is the signing of
 *   `crates/ah-voice-endpoint/src/request.rs` (`sign`), field for field: a hub
 *   that checks signatures refuses an unsigned start, and one that does not
 *   ignores the headers.
 * - {@link pairingCode} is the derivation of
 *   `crates/ah-voice-endpoint/src/code.rs`, checked against that file's known
 *   vector by the spec before it is trusted.
 *
 * No key leaves the test process; every name is an invented fixture.
 */

import { spawn, type ChildProcess } from 'node:child_process';
import {
  createHash,
  createHmac,
  generateKeyPairSync,
  randomBytes,
  sign,
  type KeyObject,
} from 'node:crypto';
import { createWriteStream } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { createInterface } from 'node:readline';

/** `PORT_ANNOUNCEMENT_PREFIX` of `crates/ah-rest-server/src/server.rs`. */
const PORT_ANNOUNCEMENT_PREFIX = '[ah-rest-server] Server listening on port ';
const HUB_START_TIMEOUT_MS = 60_000;

/** `LABEL` of `crates/ah-voice-endpoint/src/code.rs`. */
const CODE_LABEL = 'AH/voice-endpoint/pairing/code/v1';

/** `LABEL` of `crates/ah-voice-endpoint/src/request.rs`. */
const REQUEST_LABEL = 'AH/voice-endpoint/request/v1';
/** `CONTEXT_DOMAIN` of `crates/ah-vault-crypto/src/sign.rs`. */
const CONTEXT_DOMAIN = 'AH/context/v1';
/** `PAIRINGS_PATH` of `crates/ah-voice-endpoint/src/wire.rs`. */
const PAIRINGS_PATH = '/api/v1/voice/endpoints/pairings';

/** Each field with its length before it, as a big-endian u64. */
function lengthPrefixed(fields: Uint8Array[]): Buffer {
  const parts: Buffer[] = [];
  for (const field of fields) {
    const length = Buffer.alloc(8);
    length.writeBigUInt64BE(BigInt(field.length));
    parts.push(length, Buffer.from(field));
  }
  return Buffer.concat(parts);
}

/**
 * The four headers of a request signed as `endpoint` (request.rs `sign`):
 * Ed25519 over `CONTEXT_DOMAIN`, then the label and the context each
 * length-prefixed (sign.rs `context_message`), where the context is the
 * endpoint, the upper-case method, the path and query, the timestamp, the
 * nonce and the SHA-256 of the body, each length-prefixed (request.rs
 * `context`). The timestamp is RFC 3339 in UTC with milliseconds, as
 * `Date.toISOString` writes it; the nonce is 16 random bytes; both and the
 * signature are base64url without padding.
 */
export function signedRequestHeaders(
  privateKey: KeyObject,
  endpoint: string,
  method: string,
  pathAndQuery: string,
  body: Uint8Array,
  now: Date = new Date(),
): Record<string, string> {
  const timestamp = now.toISOString();
  const nonce = randomBytes(16).toString('base64url');
  return {
    'x-ah-endpoint': endpoint,
    'x-ah-timestamp': timestamp,
    'x-ah-nonce': nonce,
    'x-ah-signature': requestSignature(
      privateKey,
      endpoint,
      method,
      pathAndQuery,
      timestamp,
      nonce,
      body,
    ),
  };
}

/**
 * The signature of one request, base64url: the part of
 * {@link signedRequestHeaders} that a known vector pins
 * (`voice-endpoint-vector.check.ts`, and `a_known_vector_signs_byte_for_byte`
 * in request.rs, with the same numbers).
 */
export function requestSignature(
  privateKey: KeyObject,
  endpoint: string,
  method: string,
  pathAndQuery: string,
  timestamp: string,
  nonce: string,
  body: Uint8Array,
): string {
  const fields = [endpoint, method.toUpperCase(), pathAndQuery, timestamp, nonce].map(text =>
    Buffer.from(text, 'utf8'),
  );
  const context = lengthPrefixed([...fields, createHash('sha256').update(body).digest()]);
  const message = Buffer.concat([
    Buffer.from(CONTEXT_DOMAIN, 'utf8'),
    lengthPrefixed([Buffer.from(REQUEST_LABEL, 'utf8'), context]),
  ]);
  // Ed25519 takes no separate digest: `sign` is given null for it.
  return sign(null, message, privateKey).toString('base64url');
}

/**
 * The pairing code: HMAC-SHA256 keyed with the label over each field
 * length-prefixed (u64, big-endian), the first four bytes of the digest as a
 * big-endian u32, reduced to six digits with leading zeros.
 */
export function pairingCode(
  deviceKey: Uint8Array,
  endpointNonce: Uint8Array,
  hubNonce: Uint8Array,
  pairingId: string,
): string {
  const mac = createHmac('sha256', CODE_LABEL);
  for (const field of [deviceKey, endpointNonce, hubNonce, Buffer.from(pairingId, 'utf8')]) {
    const length = Buffer.alloc(8);
    length.writeBigUInt64BE(BigInt(field.length));
    mac.update(length);
    mac.update(field);
  }
  const n = mac.digest().readUInt32BE(0) % 1_000_000;
  return String(n).padStart(6, '0');
}

export interface PairingHub {
  /** `http://127.0.0.1:<port>`. */
  url: string;
  /** The hub's private configuration directory (its AH_HOME). */
  configDir: string;
  stop(): Promise<void>;
}

/** Start a hub with a private home, for pairing only. Its output goes to `logFile`. */
export async function startPairingHub(logFile: string): Promise<PairingHub> {
  const mockServerBin = process.env.AH_E2E_MOCK_SERVER_BIN;
  if (!mockServerBin) {
    throw new Error(
      'the pairing e2e needs AH_E2E_MOCK_SERVER_BIN; run it through ' +
        'webui/e2e-tests/start-servers.sh (just webui-test)',
    );
  }
  const home = await mkdtemp(join(tmpdir(), 'ah-pairing-hub-'));
  const configDir = join(home, 'ah-home');
  const child: ChildProcess = spawn(
    mockServerBin,
    ['--bind', '127.0.0.1:0', '--log-level', 'info', '--no-default-scenarios'],
    {
      stdio: ['ignore', 'pipe', 'pipe'],
      env: {
        PATH: process.env.PATH ?? '',
        HOME: home,
        AH_HOME: configDir,
        XDG_CONFIG_HOME: join(home, 'config'),
        AH_USER_PREFERENCES_PATH: join(home, 'user-preferences.json'),
      },
    },
  );
  const log = createWriteStream(logFile, { flags: 'a' });
  child.stderr?.pipe(log);
  const exited = new Promise<void>(resolve => child.once('exit', () => resolve()));
  const cleanup = async () => {
    if (child.exitCode === null && child.signalCode === null) child.kill('SIGKILL');
    await exited;
    log.end();
    await rm(home, { recursive: true, force: true });
  };
  let port: number;
  try {
    port = await new Promise<number>((resolve, reject) => {
      const timer = setTimeout(
        () =>
          reject(new Error(`the hub did not announce its port within ${HUB_START_TIMEOUT_MS} ms`)),
        HUB_START_TIMEOUT_MS,
      );
      child.once('exit', code => {
        clearTimeout(timer);
        reject(new Error(`the hub exited (${code}) before announcing its port; see ${logFile}`));
      });
      createInterface({ input: child.stdout! }).on('line', line => {
        log.write(`${line}\n`);
        const at = line.indexOf(PORT_ANNOUNCEMENT_PREFIX);
        if (at < 0) return;
        const announced = Number.parseInt(line.slice(at + PORT_ANNOUNCEMENT_PREFIX.length), 10);
        if (Number.isInteger(announced) && announced > 0) {
          clearTimeout(timer);
          resolve(announced);
        }
      });
    });
  } catch (error) {
    await cleanup();
    throw error;
  }
  return { url: `http://127.0.0.1:${port}`, configDir, stop: cleanup };
}

/** A pairing an endpoint asked for, and the code it shows. */
export interface AskedPairing {
  pairingId: string;
  expiresAt: string;
  /** The code the endpoint shows; the hub never returns it. */
  code: string;
  /** The endpoint's public key, base64url. */
  publicKey: string;
}

/** The endpoint asks `hubUrl` to pair, as `deviceName`, and derives its code. */
export async function askToPair(hubUrl: string, deviceName: string): Promise<AskedPairing> {
  const { publicKey, privateKey } = generateKeyPairSync('ed25519');
  const jwk = publicKey.export({ format: 'jwk' });
  if (typeof jwk.x !== 'string') throw new Error('Ed25519 key without a public part');
  const deviceKey = Buffer.from(jwk.x, 'base64url');
  const nonce = randomBytes(32);
  const start = JSON.stringify({
    deviceName,
    publicKey: jwk.x,
    surface: { kind: 'endpoint', mic: true, speaker: true, screen: 'none' },
    nonce: nonce.toString('base64url'),
  });
  const response = await fetch(`${hubUrl}${PAIRINGS_PATH}`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      // With no id yet, the endpoint signs as its key (step 2).
      // fetch sends the string as UTF-8: the bytes signed are the bytes sent.
      ...signedRequestHeaders(privateKey, jwk.x, 'POST', PAIRINGS_PATH, Buffer.from(start, 'utf8')),
    },
    body: start,
  });
  const body = (await response.json()) as Record<string, unknown>;
  if (response.status !== 201) {
    throw new Error(`the hub refused the pairing (${response.status}): ${JSON.stringify(body)}`);
  }
  const { pairingId, hubNonce, expiresAt } = body;
  if (
    typeof pairingId !== 'string' ||
    typeof hubNonce !== 'string' ||
    typeof expiresAt !== 'string'
  ) {
    throw new Error(`the hub's answer lacks a field: ${JSON.stringify(body)}`);
  }
  return {
    pairingId,
    expiresAt,
    publicKey: jwk.x,
    code: pairingCode(deviceKey, nonce, Buffer.from(hubNonce, 'base64url'), pairingId),
  };
}
