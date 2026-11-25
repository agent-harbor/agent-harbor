/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The onboarding page's live services: the REST client.
 */

import { apiClient } from '../../lib/api';
import type { OnboardingPageServices } from './services';

export function createLiveOnboardingPageServices(): OnboardingPageServices {
  return { api: apiClient };
}
