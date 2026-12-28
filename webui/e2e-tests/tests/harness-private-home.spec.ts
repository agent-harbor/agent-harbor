/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The harness's mock REST server has a home of the run's own
 * (start-servers.sh): what the hub code writes into its configuration
 * directory lands there, never in the developer's.
 *
 * The spec makes the hub write such a file, by pairing a voice endpoint
 * (specs/Voice-Apps.md § Pairing and signed requests: a paired endpoint gets
 * its entry in `voice-endpoints.toml`), and finds the entry in the run's
 * directory. It refuses to pair at all unless the harness names that
 * directory, so against a harness without a private home it fails before the
 * hub could write anything.
 *
 * # Mocks
 *
 * None: the harness's own `mock_server` (the real `ah-rest-server` pairing
 * handlers); the endpoint is test-helpers/voice-endpoint.ts.
 */

import { existsSync, readFileSync } from 'node:fs';
import { join, resolve } from 'node:path';

import { expect, test } from '@playwright/test';

import { askToPair } from '../test-helpers/voice-endpoint';

test("the mock hub writes its configuration into the run, not the developer's home", async () => {
  const ahHome = process.env.AH_E2E_MOCK_AH_HOME;
  const runDir = process.env.TEST_RUN_DIR;
  const hubUrl = process.env.MOCK_API_BASE_URL;
  // Without these the harness gave the hub no home of its own: stop before
  // pairing, which would write into the developer's configuration.
  expect(ahHome, 'start-servers.sh must export AH_E2E_MOCK_AH_HOME').toBeTruthy();
  expect(runDir, 'start-servers.sh must export TEST_RUN_DIR').toBeTruthy();
  expect(hubUrl, 'start-servers.sh must export MOCK_API_BASE_URL').toBeTruthy();
  expect(resolve(ahHome!).startsWith(`${resolve(runDir!)}/`)).toBe(true);

  // A name no other spec uses, so the entry found is this pairing's.
  const deviceName = `harness home ${Date.now()}`;
  const asked = await askToPair(hubUrl!, deviceName);
  const confirmed = await fetch(
    `${hubUrl}/api/v1/voice/endpoints/pairings/${encodeURIComponent(asked.pairingId)}/confirm`,
    {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ code: asked.code, room: 'harness' }),
    },
  );
  expect(confirmed.status).toBe(201);
  const { endpoint } = (await confirmed.json()) as { endpoint: { endpointId: string } };

  try {
    const file = join(ahHome!, 'voice-endpoints.toml');
    expect(existsSync(file)).toBe(true);
    expect(readFileSync(file, 'utf8')).toContain(deviceName);
  } finally {
    // Unpair, so the shared hub's registry is as it was for other specs.
    await fetch(`${hubUrl}/api/v1/voice/endpoints/${encodeURIComponent(endpoint.endpointId)}`, {
      method: 'DELETE',
    });
  }
});
