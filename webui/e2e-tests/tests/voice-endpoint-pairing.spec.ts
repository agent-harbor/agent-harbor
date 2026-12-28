/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Voice-endpoint pairing from the trusted device's side, end to end
 * (specs/Voice-Apps.md § Pairing and signed requests, step 4 and
 * "Unpairing"): the pairing screen's calls
 * (`ApiClient`, js-libs/rest-client) against a real hub's routes.
 *
 * An endpoint asks to pair (test-helpers/voice-endpoint.ts, the one place the
 * endpoint's side lives) and derives the code it would show, as
 * crates/ah-voice-endpoint/src/code.rs does. The screen's calls then:
 *
 * - list the waiting pairing, without any code;
 * - refuse a wrong code, then pair with the right one and a room;
 * - list the endpoint in the registry, change its room, and unpair it;
 * - see a pairing cancelled by its third wrong code, and one cancelled by
 *   the user, refuse even the right code as ended.
 *
 * # Mocks
 *
 * None on the hub's side: `mock_server` serves the real `ah-rest-server`
 * pairing handlers and database, with a private home so pairing writes no
 * file of the developer's. The endpoint is this test rather than a device;
 * the request and code derivation are the device's, checked against the
 * derivation's known vector first.
 */

import { execFileSync } from 'node:child_process';
import { join } from 'node:path';
import { existsSync } from 'node:fs';

import { expect, test } from '@playwright/test';

import { ApiClient } from '../../../js-libs/rest-client/src/client.js';
import { ApiClientError } from '../../../js-libs/rest-client/src/errors.js';
import {
  askToPair,
  pairingCode,
  startPairingHub,
  type PairingHub,
} from '../test-helpers/voice-endpoint';

/** A code that is not `code`: the next one, wrapping at 999999. */
function otherCode(code: string): string {
  return String((Number(code) + 1) % 1_000_000).padStart(6, '0');
}

test.describe('voice-endpoint pairing against a real hub', () => {
  let hub: PairingHub;
  let api: ApiClient;

  test.beforeAll(async () => {
    hub = await startPairingHub(test.info().outputPath('pairing-hub.log'));
    api = new ApiClient({ baseUrl: `${hub.url}/api/v1` });
  });

  test.afterAll(async () => {
    await hub?.stop();
  });

  test('the helper derives the code as the endpoint and hub do', () => {
    // The known vector of crates/ah-voice-endpoint/src/code.rs.
    expect(
      pairingCode(
        new Uint8Array(32).fill(1),
        new Uint8Array(32).fill(2),
        new Uint8Array(32).fill(3),
        'p-1',
      ),
    ).toBe('142801');
  });

  test('the helper signs the known vector byte for byte', () => {
    // The same vector is pinned in crates/ah-voice-endpoint/src/request.rs.
    const check = join(__dirname, '../test-helpers/voice-endpoint-vector.check.ts');
    const said = execFileSync(process.execPath, ['--experimental-strip-types', check], {
      encoding: 'utf8',
    });
    expect(said).toContain('the known vector matches');
  });

  test('pairs with the typed code, then changes the room and unpairs', async () => {
    const asked = await askToPair(hub.url, 'Kitchen speaker');

    const waiting = await api.listVoiceEndpointPairings();
    const listed = waiting.find(p => p.pairingId === asked.pairingId);
    expect(listed).toEqual({
      pairingId: asked.pairingId,
      deviceName: 'Kitchen speaker',
      surface: expect.objectContaining({ kind: 'endpoint', mic: true, speaker: true }),
      expiresAt: expect.any(String),
    });
    // The hub's own answer carries no code, not only the client's reading of it.
    const raw = await (await fetch(`${hub.url}/api/v1/voice/endpoints/pairings`)).json();
    expect(JSON.stringify(raw)).not.toContain('"code"');

    expect(
      await api.confirmVoiceEndpointPairing(asked.pairingId, otherCode(asked.code), 'kitchen'),
    ).toEqual({ outcome: 'wrong_code', cancelled: false });

    const paired = await api.confirmVoiceEndpointPairing(
      asked.pairingId,
      `${asked.code.slice(0, 3)} ${asked.code.slice(3)}`,
      ' kitchen ',
    );
    expect(paired.outcome).toBe('paired');
    if (paired.outcome !== 'paired') return;
    expect(paired.endpoint).toMatchObject({
      deviceName: 'Kitchen speaker',
      room: 'kitchen',
      surface: expect.objectContaining({ kind: 'endpoint' }),
      lastSeenAt: null,
    });
    const { endpointId } = paired.endpoint;

    expect((await api.listVoiceEndpointPairings()).map(p => p.pairingId)).not.toContain(
      asked.pairingId,
    );
    expect((await api.listVoiceEndpoints()).map(e => e.endpointId)).toContain(endpointId);
    // Pairing wrote the hub's config in its private home.
    expect(existsSync(join(hub.configDir, 'voice-endpoints.toml'))).toBe(true);

    expect(await api.setVoiceEndpointRoom(endpointId, 'hall')).toMatchObject({
      endpointId,
      room: 'hall',
    });
    expect((await api.listVoiceEndpoints()).find(e => e.endpointId === endpointId)?.room).toBe(
      'hall',
    );

    await api.unpairVoiceEndpoint(endpointId);
    expect((await api.listVoiceEndpoints()).map(e => e.endpointId)).not.toContain(endpointId);
    const again = await api.unpairVoiceEndpoint(endpointId).catch((e: unknown) => e);
    expect(again).toBeInstanceOf(ApiClientError);
    expect((again as ApiClientError).status).toBe(404);
  });

  test('the third wrong code cancels the pairing, and the right one then ends', async () => {
    const asked = await askToPair(hub.url, 'Hall speaker');
    const wrong = otherCode(asked.code);
    for (const cancelled of [false, false, true]) {
      expect(await api.confirmVoiceEndpointPairing(asked.pairingId, wrong, 'hall')).toEqual({
        outcome: 'wrong_code',
        cancelled,
      });
    }
    expect(await api.confirmVoiceEndpointPairing(asked.pairingId, asked.code, 'hall')).toEqual({
      outcome: 'ended',
      status: 410,
    });
    expect((await api.listVoiceEndpointPairings()).map(p => p.pairingId)).not.toContain(
      asked.pairingId,
    );
  });

  test('a pairing the user cancelled refuses even the right code', async () => {
    const asked = await askToPair(hub.url, 'Office speaker');
    await api.cancelVoiceEndpointPairing(asked.pairingId);
    expect(await api.confirmVoiceEndpointPairing(asked.pairingId, asked.code, 'office')).toEqual({
      outcome: 'ended',
      status: 410,
    });
    const twice = await api.cancelVoiceEndpointPairing(asked.pairingId).catch((e: unknown) => e);
    expect(twice).toBeInstanceOf(ApiClientError);
  });
});
