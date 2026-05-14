/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Shared REST API surface for cross-frontend WebUI code.
 *
 * This module deliberately does not create an environment-specific client.
 * Hosts such as the SolidStart app, Electron bundle, or VS Code extension
 * configure their own base URL or message bridge and pass the resulting client
 * into the shared services.
 */

export * from '@agent-harbor/rest-client';

import type { createApiClient } from '@agent-harbor/rest-client';

export type RestApiClient = ReturnType<typeof createApiClient>;
