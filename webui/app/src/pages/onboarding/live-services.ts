/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The onboarding page's live services: the REST client.
 */

import {
  toOnboardCompletePayload,
  type SessionImportSelection,
  type SessionImportSelectionInput,
} from '../../components/onboarding/session-import-settings';
import { apiClient } from '../../lib/api';
import { resolveServerApiTarget } from '../../lib/api-target';
import type { OnboardingPageServices } from './services';

function onboardApiUrl(path: string): string {
  return typeof window !== 'undefined' ? path : `${resolveServerApiTarget()}${path}`;
}

async function loadSessionImportStatusFromServer(): Promise<SessionImportSelectionInput | null> {
  try {
    const response = await fetch(onboardApiUrl('/api/onboard/status'));
    if (!response.ok) return null;
    const data = (await response.json()) as {
      session_import?: SessionImportSelectionInput | null;
    };
    return data.session_import ?? null;
  } catch {
    return null;
  }
}

async function extractErrorDetail(response: Response): Promise<string> {
  try {
    const text = await response.text();
    if (!text.trim()) return response.statusText || `HTTP ${response.status}`;
    try {
      const parsed = JSON.parse(text) as { error?: unknown; message?: unknown; detail?: unknown };
      const msg = parsed.error ?? parsed.message ?? parsed.detail;
      if (typeof msg === 'string' && msg.trim()) return msg.trim();
    } catch {
      // Plain text error body
    }
    return text.trim();
  } catch {
    return response.statusText || `HTTP ${response.status}`;
  }
}

async function completeOnboardingOnServer(sessionImport: SessionImportSelection): Promise<void> {
  const response = await fetch(onboardApiUrl('/api/onboard/complete'), {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(toOnboardCompletePayload(sessionImport)),
  });
  if (!response.ok) {
    const detail = await extractErrorDetail(response);
    throw new Error(`Onboarding completion failed (${response.status}): ${detail}`);
  }
}

export function createLiveOnboardingPageServices(): OnboardingPageServices {
  return {
    api: apiClient,
    loadSessionImportStatus: loadSessionImportStatusFromServer,
    completeOnboarding: completeOnboardingOnServer,
  };
}
