/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Regression tests: the Settings page must degrade, not crash, when the REST
 * API is unreachable.
 *
 * A Solid resource accessor RETHROWS the fetcher's error on every read once
 * the fetch has rejected (`read()` in solid-js: `if (err !== undefined && !pr)
 * throw err`). The Settings voice tab originally guarded with
 * `resource() ?? fallback` and `!resource() && !resource.error`, both of which
 * read the value FIRST — so the throw happened before the guard could run and
 * the "could not be loaded" fallback was unreachable. With no ErrorBoundary
 * around the page, a failing `/api/v1/user/preferences` or
 * `/api/v1/voice/tts/backends` took the whole render down.
 *
 * This surfaced as a flaky Storybook smoke test (`Pages/Settings ›
 * VoiceSettings`): whether the story failed depended on whether the rejection
 * landed during the initial render pass or after it.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, cleanup, waitFor } from '@solidjs/testing-library';
import { createResource, createRoot } from 'solid-js';

const getUserPreferences = vi.fn();
const getVoiceTtsBackends = vi.fn();

// The Settings page reads a module-level `apiClient` singleton, so the seam
// has to be mocked at the module boundary rather than injected.
vi.mock('~/lib/api', async () => {
  const actual = await vi.importActual<typeof import('~/lib/api')>('~/lib/api');
  return {
    ...actual,
    apiClient: {
      getUserPreferences: (...args: unknown[]) => getUserPreferences(...args),
      getVoiceTtsBackends: (...args: unknown[]) => getVoiceTtsBackends(...args),
    },
  };
});

vi.mock('@solidjs/meta', () => ({
  Title: () => null,
  Meta: () => null,
}));

import Settings from '../(app)/settings';

describe('Solid resource error semantics (the assumption this fix rests on)', () => {
  it('rethrows the fetcher error when the accessor is read', async () => {
    const boom = new Error('Network Error: Not Found');

    await createRoot(async dispose => {
      const [resource] = createResource(() => Promise.reject(boom));
      await waitFor(() => expect(resource.error).toBe(boom));

      // This is precisely why `resource() ?? fallback` could never fall back.
      expect(() => resource()).toThrow(boom);
      // …while `.error` is a plain signal read and is always safe.
      expect(resource.error).toBe(boom);

      dispose();
    });
  });
});

describe('Settings page with a failing REST API', () => {
  beforeEach(() => {
    getUserPreferences.mockRejectedValue(new Error('Network Error: Not Found'));
    getVoiceTtsBackends.mockRejectedValue(new Error('Network Error: Not Found'));
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('surfaces the degraded-state message instead of crashing the render', async () => {
    const { container } = render(() => <Settings initialTab="voice" />);

    // Both fetchers must have been attempted — otherwise this test would pass
    // vacuously without ever entering the errored-resource path.
    await waitFor(() => {
      expect(getUserPreferences).toHaveBeenCalled();
      expect(getVoiceTtsBackends).toHaveBeenCalled();
    });

    // Reaching this text proves the `ttsEngines` memo evaluated to the
    // fallback rather than rethrowing: pre-fix, the read threw here and the
    // branch producing this copy was unreachable.
    await waitFor(() => {
      expect(container.textContent).toContain('Configured voice engines could not be loaded');
    });

    expect(container.textContent).not.toContain('Loading configured voice engines');
  });
});

describe('Settings page while the REST API is still in flight', () => {
  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('still shows the loading placeholder for pending resources', async () => {
    // Guards the other side of the fix: routing reads through the `settled*`
    // helpers must not collapse "pending" into "errored".
    getUserPreferences.mockReturnValue(new Promise(() => {}));
    getVoiceTtsBackends.mockReturnValue(new Promise(() => {}));

    const { container } = render(() => <Settings initialTab="voice" />);

    await waitFor(() => {
      expect(container.textContent).toContain('Loading configured voice engines');
    });

    expect(container.textContent).not.toContain('Configured voice engines could not be loaded');
  });
});
