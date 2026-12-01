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
import { TelemetryBadgeClient } from '@agent-harbor/webui-shared/services/telemetry-badge-client';
import { TelemetryHealthClient } from '@agent-harbor/webui-shared/services/telemetry-health-client';
import { resolveServerApiTarget } from './api-target';
import { createAuthAwareFetch } from './auth-redirect';

const isBrowser = typeof window !== 'undefined';

const API_BASE = isBrowser ? '/api/v1' : `${resolveServerApiTarget()}/api/v1`;

/**
 * The WebUI's single API client.
 *
 * In the browser its transport is wrapped by {@link createAuthAwareFetch}, so an
 * unauthenticated response (HTTP 401) from ANY endpoint sends the viewer to the
 * sign-in route instead of leaving each call site to remember. See
 * `./auth-redirect` for why this belongs in the transport. On the server the
 * plain client is used: SSR has no browser to navigate. Either way it names
 * the WebUI as the origin of the tasks it creates.
 */
export const apiClient = isBrowser
  ? createApiClient({
      baseUrl: API_BASE,
      fetch: createAuthAwareFetch(),
      // Every task the WebUI creates records it as its sessions' origin
      // (specs/Session-Lifecycle.md FES-AREQ10).
      originFrontEnd: 'webui',
    })
  : createApiClient({ baseUrl: API_BASE, originFrontEnd: 'webui' });

/**
 * The OpenTelemetry export-health client (Settings → Telemetry). It shares the
 * WebUI client's base URL and, in the browser, its 401-to-sign-in transport.
 */
export const telemetryHealthClient = new TelemetryHealthClient(
  isBrowser ? { baseUrl: API_BASE, fetch: createAuthAwareFetch() } : { baseUrl: API_BASE },
);

/**
 * The public telemetry badge settings client (Settings → Public Badge). It
 * shares the WebUI client's base URL and, in the browser, its 401-to-sign-in
 * transport.
 */
export const telemetryBadgeClient = new TelemetryBadgeClient(
  isBrowser ? { baseUrl: API_BASE, fetch: createAuthAwareFetch() } : { baseUrl: API_BASE },
);
