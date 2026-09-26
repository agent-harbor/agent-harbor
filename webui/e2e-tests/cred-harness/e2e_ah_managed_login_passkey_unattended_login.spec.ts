/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * M3 verification — `e2e_ah_managed_login_passkey_unattended_login` (the
 * centerpiece).
 *
 * The AH-managed **login passkey**: in a one-time enrollment AH mints a software
 * passkey (a real ES256 keypair), the user registers its PUBLIC key on the
 * provider account, and AH seals the PRIVATE key. Thereafter the login flow AH
 * drives — navigated to the *provider's* origin — completes the WebAuthn ceremony
 * itself by loading that credential into the driven browser via a **CDP virtual
 * authenticator** (`WebAuthn.addVirtualAuthenticator` + `addCredential`). Login
 * becomes fully unattended, with no remote-desktop escalation.
 *
 * This spec drives REAL Chromium against the hermetic `ah-cred-test-server`,
 * which behaves as a genuine relying party: it verifies the ES256 assertion the
 * virtual authenticator produces against the registered public key before
 * minting. The negative leg confirms an **attestation-enforcing** provider
 * REJECTS the non-attested software passkey, forcing D4 (human) escalation.
 *
 * The mock is reached via `localhost` (not `127.0.0.1`) because Chromium rejects
 * a bare IP as a WebAuthn RP id; `localhost` is a valid, secure-context RP id.
 *
 * The WebAuthn virtual authenticator is a Chromium-only CDP feature; on a
 * non-Chromium fallback the test self-skips with a clear message.
 */

import { test, expect, type BrowserContext, type Page } from '@playwright/test';
import { CredMockServer } from './support/mock-server';

/** Chrome DevTools Protocol wants standard base64; the mock speaks base64url. */
function b64urlToB64(s: string): string {
  let out = s.replace(/-/g, '+').replace(/_/g, '/');
  while (out.length % 4) out += '=';
  return out;
}

/** Reach the loopback mock via `localhost` so its host is a valid RP id. */
function localhostOrigin(baseUrl: string): string {
  return baseUrl.replace('127.0.0.1', 'localhost');
}

interface ManagedPasskey {
  credential_id: string; // base64url
  private_key_pkcs8: string; // base64url PKCS#8
  public_key_sec1: string; // base64url SEC1
}

/**
 * Provision a CTAP2 internal virtual authenticator via CDP. Must run before the
 * ceremony (in a secure context). Returns the CDP client + id, or null when
 * WebAuthn/CDP is unavailable (non-Chromium fallback).
 */
async function addVirtualAuthenticator(
  context: BrowserContext,
  page: Page,
): Promise<{
  client: Awaited<ReturnType<BrowserContext['newCDPSession']>>;
  authenticatorId: string;
} | null> {
  let client;
  try {
    client = await context.newCDPSession(page);
    await client.send('WebAuthn.enable');
  } catch {
    return null;
  }
  const { authenticatorId } = await client.send('WebAuthn.addVirtualAuthenticator', {
    options: {
      protocol: 'ctap2',
      transport: 'internal',
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
  return { client, authenticatorId };
}

test.describe('e2e_ah_managed_login_passkey_unattended_login', () => {
  test('the driven browser completes the provider WebAuthn login unattended via a CDP virtual authenticator, and an attestation-enforcing provider forces escalation', async ({
    page,
    context,
  }) => {
    // --- 1. Provision the virtual authenticator BEFORE navigation. -----------
    const va = await addVirtualAuthenticator(context, page);
    test.skip(
      va === null,
      'WebAuthn virtual authenticator unavailable (non-Chromium browser); ' +
        'the AH-managed-login-passkey ceremony is Chromium-verified in CI',
    );
    const { client, authenticatorId } = va!;

    // ======================================================================
    // POSITIVE: a non-attested software passkey completes login unattended.
    // ======================================================================
    const server = await CredMockServer.start();
    try {
      const origin = localhostOrigin(server.baseUrl);
      const rpId = 'localhost';

      // --- 2. One-time enrollment: AH mints the managed passkey and the user
      //        registers its public key on the provider (done in one mock call).
      const mintResp = await page.request.post(`${origin}/api/webauthn/mint-managed-passkey`, {
        data: { rp_id: rpId, origin },
      });
      expect(mintResp.ok(), 'a non-attesting provider accepts the managed passkey').toBeTruthy();
      const passkey = (await mintResp.json()) as ManagedPasskey;
      expect(passkey.credential_id).toBeTruthy();
      expect(passkey.private_key_pkcs8).toBeTruthy();

      // --- 3. Load the sealed private key into the driven browser's virtual
      //        authenticator (this is the "mint a passkey in the AH browser
      //        profile" capability — AH holds the private key, provider holds the
      //        public key).
      await client.send('WebAuthn.addCredential', {
        authenticatorId,
        credential: {
          credentialId: b64urlToB64(passkey.credential_id),
          isResidentCredential: false,
          rpId,
          privateKey: b64urlToB64(passkey.private_key_pkcs8),
          signCount: 0,
        },
      });

      // --- 4. Drive the provider's WebAuthn login. The ceremony page runs
      //        navigator.credentials.get against the virtual authenticator,
      //        unattended; the mock verifies the ES256 assertion and mints.
      await page.goto(`${origin}/webauthn/ceremony`);
      await expect(page.getByTestId('login-success')).toBeVisible({ timeout: 20_000 });
      const token = await page.getByTestId('minted-token').innerText();
      expect(token, 'a token was minted on a genuinely verified assertion').toContain(
        'mock-webauthn-token-',
      );
      // No human escalation surface was involved — the login completed in AH's
      // own driven browser.
      await expect(page.getByTestId('login-error')).toHaveCount(0);
    } finally {
      await server.stop();
    }

    // ======================================================================
    // NEGATIVE: an attestation-enforcing provider REJECTS the soft passkey →
    // the AH-managed-login-passkey mechanism is unavailable, forcing D4
    // (human) escalation.
    // ======================================================================
    const strict = await CredMockServer.start({ attestation_required: true });
    try {
      const origin = localhostOrigin(strict.baseUrl);
      const mintResp = await page.request.post(`${origin}/api/webauthn/mint-managed-passkey`, {
        data: { rp_id: 'localhost', origin },
      });
      expect(
        mintResp.status(),
        'an attestation-enforcing provider rejects a non-attested software passkey',
      ).toBe(403);
      const body = (await mintResp.json()) as { error?: string };
      expect(body.error).toBe('attestation_required');
      // With enrollment refused, there is no credential to load and no ceremony
      // to run unattended: the flow must fall back to D4 human escalation. We
      // assert the mechanism is genuinely unavailable (no managed passkey minted)
      // rather than fabricating a login.
    } finally {
      await strict.stop();
    }
  });
});
