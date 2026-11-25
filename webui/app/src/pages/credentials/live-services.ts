/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Credentials & Sessions page's live services: the REST client and the
 * browser's clipboard.
 */

import { apiClient } from '../../lib/api';
import type { CredentialsPageServices } from './services';

export function createLiveCredentialsPageServices(): CredentialsPageServices {
  return {
    api: apiClient,
    clipboard: { writeText: text => navigator.clipboard.writeText(text) },
  };
}
