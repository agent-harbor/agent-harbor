/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the onboarding page (`/onboarding`) is given (WTA-AREQ4): the
 * organization calls the platform's onboarding wizard makes (create the
 * organization, invite the team). A story or test supplies a stand-in.
 */

import type { OnboardingApi } from '@agent-harbor/platform-contract/onboarding';

export interface OnboardingPageServices {
  api: OnboardingApi;
}
