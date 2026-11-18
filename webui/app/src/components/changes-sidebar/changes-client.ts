/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Chooses the `ChangesApi` a page uses: the real REST client, or the in-memory
 * mock while the server routes are not on `agents`
 * (`USE_MOCK_CHANGES_API_BY_DEFAULT`, overridable per page with `?mock=0|1`).
 */

import { createAuthAwareFetch } from '../../lib/auth-redirect';
import { createHttpChangesApi, type ChangesApi } from './changes-api';
import { USE_MOCK_CHANGES_API_BY_DEFAULT } from './changes-config';
import { createMockChangesApi } from './changes-mock';

export function shouldUseMock(search: string): boolean {
  const flag = new URLSearchParams(search).get('mock');
  if (flag === '1' || flag === 'true') return true;
  if (flag === '0' || flag === 'false') return false;
  return USE_MOCK_CHANGES_API_BY_DEFAULT;
}

let sharedMock: ChangesApi | undefined;

/** One mock per page load, so approving on one page shows on the next in the same tab. */
export function resolveChangesApi(search: string): ChangesApi {
  if (shouldUseMock(search)) {
    sharedMock ??= createMockChangesApi({ latencyMs: 120 });
    return sharedMock;
  }
  // Browser only: the sidebar fetches on mount, never during SSR. A 401 sends the
  // viewer to sign-in like every other WebUI call.
  return createHttpChangesApi(
    typeof window !== 'undefined' ? { fetchImpl: createAuthAwareFetch() } : {},
  );
}
