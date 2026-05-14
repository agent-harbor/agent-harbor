/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type { UserPreferences } from '../src/types.js';

describe('test_rest_client_user_preferences', () => {
  it('persists the Open IDE preference through the existing preferences endpoint', async () => {
    const storedPreference: UserPreferences = { open_ide_preference: 'cursor' };
    const fetchMock = vi.fn(async () => {
      return new Response(JSON.stringify(storedPreference), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const response = await client.updateUserPreferences({ open_ide_preference: 'cursor' });

    expect(response).toEqual(storedPreference);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/user/preferences',
      expect.objectContaining({
        method: 'PUT',
        body: JSON.stringify({ open_ide_preference: 'cursor' }),
      }),
    );
  });
});
