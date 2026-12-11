/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The calls' live services (WTA-AREQ4): this tab's ring services and its
 * answered-call services (lib/voice/calls/api-services.ts and answered.ts)
 * over the WebUI's one REST client, so the shell rings from the hub's ring
 * stream and holds the call it answers (specs/WebUI-PRD.md § Incoming
 * Calls, WCALL-AREQ1 and WCALL-AREQ4), and one tab per browser rings aloud
 * (WCALL-AREQ2). Stories and tests use stand-ins/calls.ts instead, with no
 * ring alert, so they play no audio.
 */

import { apiClient } from '../../lib/api.js';
import {
  createBrowserAnsweredCallServices,
  type AnsweredCallServices,
} from '../../lib/voice/calls/answered';
import type { Accessor } from 'solid-js';

import { createBrowserCallsServices } from '../../lib/voice/calls/api-services';
import { startBrowserRingAlert } from '../../lib/voice/calls/ring-alert-browser';
import type { CallsServices, Ring } from '../../lib/voice/calls/rings';

/** This tab's ring and answered-call services, as `AppShellView` takes them. */
export function createLiveCallsServices(): {
  calls: CallsServices;
  answeredCalls: AnsweredCallServices;
  ringAlert: (rings: Accessor<Ring[]>) => void;
} {
  const calls = createBrowserCallsServices(apiClient);
  return {
    calls,
    answeredCalls: createBrowserAnsweredCallServices(apiClient, calls.surface),
    // The tone and the system notification, from one tab per browser (WCALL-AREQ2).
    ringAlert: startBrowserRingAlert,
  };
}
