/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Phase S.8 / Wave D: REST base URL helper shared by the WebUI's
 * Scheduled Tasks pages.  Matches `lib/api.ts`'s SSR-aware base-URL
 * resolution.
 */

const SSR_SERVER_URL =
  typeof process !== 'undefined' ? process.env?.['SSR_SERVER_URL']?.replace(/\/$/, '') : undefined;

export const API_BASE_URL =
  typeof window !== 'undefined' ? '/api/v1' : `${SSR_SERVER_URL ?? 'http://localhost:3001'}/api/v1`;
