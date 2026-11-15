/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: Apache-2.0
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

  it('persists partial voice preferences through the existing preferences endpoint', async () => {
    const storedPreference: UserPreferences = {
      open_ide_preference: 'cursor',
      voice_preferences: {
        audio_mode: 'always-on',
        tts_engine_id: 'fixture-tts',
        tts_voice_id: 'fixture-voice',
        leader_phrase: 'Harbor',
        wake_phrase: 'please',
        screen_context_mode: 'vision-summary',
        always_on_enabled: true,
      },
    };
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

    const response = await client.updateUserPreferences({
      voice_preferences: {
        tts_engine_id: 'fixture-tts',
        tts_voice_id: 'fixture-voice',
      },
    });

    expect(response).toEqual(storedPreference);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/user/preferences',
      expect.objectContaining({
        method: 'PUT',
        body: JSON.stringify({
          voice_preferences: {
            tts_engine_id: 'fixture-tts',
            tts_voice_id: 'fixture-voice',
          },
        }),
      }),
    );
  });

  it('writes only show_real_cost for the Show real cost choice (WPAR-AREQ1)', async () => {
    const storedPreference: UserPreferences = { theme: 'dark', show_real_cost: false };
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

    expect(await client.updateUserPreferences({ show_real_cost: false })).toEqual(storedPreference);
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/user/preferences',
      expect.objectContaining({ method: 'PUT', body: '{"show_real_cost":false}' }),
    );
  });
});
