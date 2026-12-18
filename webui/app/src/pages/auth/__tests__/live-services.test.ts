/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted auth pages' live wiring (live-services.ts): the signed-in
 * account's email the invitation page compares (AUTH-46) is the API's
 * `getMe().email`, or null when there is none or the read fails; signing out
 * reports whether the browser session ended. The page's ViewModel tests use
 * stub services, so they cannot see a wrong field or an inverted result here.
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  getMe: vi.fn(),
  signOutBrowser: vi.fn(),
}));

vi.mock('../../../lib/api', () => ({ apiClient: api }));

import { createLiveAuthPageServices } from '../live-services';

describe('live auth page services', () => {
  beforeEach(() => {
    api.getMe.mockReset();
    api.signOutBrowser.mockReset();
  });

  it('reads the signed-in email from getMe', async () => {
    api.getMe.mockResolvedValue({ email: 'bob@example.com', name: 'Bob' });
    await expect(createLiveAuthPageServices().signedInEmail()).resolves.toBe('bob@example.com');
  });

  it('answers null when getMe has no email or fails', async () => {
    api.getMe.mockResolvedValueOnce({ email: '', name: 'Bob' });
    await expect(createLiveAuthPageServices().signedInEmail()).resolves.toBeNull();
    api.getMe.mockRejectedValueOnce(new Error('401'));
    await expect(createLiveAuthPageServices().signedInEmail()).resolves.toBeNull();
  });

  it('reports whether signing out ended the session', async () => {
    api.signOutBrowser.mockResolvedValueOnce(undefined);
    await expect(createLiveAuthPageServices().signOut()).resolves.toBe(true);
    api.signOutBrowser.mockRejectedValueOnce(new Error('500'));
    await expect(createLiveAuthPageServices().signOut()).resolves.toBe(false);
  });
});
