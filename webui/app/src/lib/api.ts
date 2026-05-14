/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * SolidStart WebUI REST client glue.
 *
 * Shared API types and client factories live in @agent-harbor/webui-shared.
 * This app module only chooses the WebUI base URL.
 */

export * from '@agent-harbor/webui-shared/api';

import { createApiClient } from '@agent-harbor/webui-shared/api';

const SSR_SERVER_URL =
  typeof process !== 'undefined' ? process.env?.['SSR_SERVER_URL']?.replace(/\/$/, '') : undefined;

const API_BASE =
  typeof window !== 'undefined' ? '/api/v1' : `${SSR_SERVER_URL ?? 'http://localhost:3001'}/api/v1`;

export const apiClient = createApiClient(API_BASE);
