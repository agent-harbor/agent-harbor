/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The onboarding page's live services: the REST client.
 */

import {
  toOnboardCompletePayload,
  type SessionImportSelection,
} from '../../components/onboarding/session-import-settings';
import { apiClient } from '../../lib/api';
import { resolveServerApiTarget } from '../../lib/api-target';
import type { OnboardingPageServices } from './services';

async function completeOnboardingOnServer(sessionImport: SessionImportSelection): Promise<void> {
  const url =
    typeof window !== 'undefined'
      ? '/api/onboard/complete'
      : `${resolveServerApiTarget()}/api/onboard/complete`;
  await fetch(url, {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify(toOnboardCompletePayload(sessionImport)),
  });
}

export function createLiveOnboardingPageServices(): OnboardingPageServices {
  return {
    api: apiClient,
    completeOnboarding: completeOnboardingOnServer,
  };
}
