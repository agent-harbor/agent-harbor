/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the onboarding page (`/onboarding`) is given (WTA-AREQ4): the
 * organization calls the platform's onboarding wizard makes (create the
 * organization, invite the team). A story or test supplies a stand-in.
 */

import type { OnboardingApi } from '@agent-harbor/platform-contract/onboarding';

import type {
  SessionImportSelection,
  SessionImportSelectionInput,
} from '../../components/onboarding/session-import-settings';

export interface OnboardingPageServices {
  api: OnboardingApi;
  /**
   * Optional initial hydration of the server's real supported third-party
   * session-import catalog and saved preference (`GET /api/onboard/status`).
   */
  loadSessionImportStatus?: () => Promise<SessionImportSelectionInput | null>;
  /**
   * Persist onboarding completion and trigger third-party session import
   * (`POST /api/onboard/complete`) with the selected agents (defaulting to
   * `"Import all"` when Advanced settings is never opened).
   */
  completeOnboarding?: (sessionImport: SessionImportSelection) => Promise<void>;
}
