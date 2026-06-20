/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: REST base URL helper shared by the WebUI's
 * Scheduled Tasks pages.  Matches `lib/api.ts`'s SSR-aware base-URL
 * resolution.
 */

import { resolveServerApiTarget } from './api-target';

export const API_BASE_URL =
  typeof window !== 'undefined' ? '/api/v1' : `${resolveServerApiTarget()}/api/v1`;
