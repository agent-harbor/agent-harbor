/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The hosted auth pages' live services: the platform contract's submissions
 * (the commercial implementations when the platform submodule is built in,
 * its open-source stubs otherwise) over the cookie-session-aware API client.
 */

import {
  submitAcceptInvitation,
  submitVerifyEmail,
} from '@agent-harbor/platform-contract/viewmodel/auth-vm';
import { submitDeviceDecision } from '@agent-harbor/platform-contract/viewmodel/device-verification-vm';

import { apiClient } from '../../lib/api';
import type { AuthPageServices } from './services';

export function createLiveAuthPageServices(): AuthPageServices {
  return {
    api: apiClient,
    verifyEmail: token => submitVerifyEmail(apiClient, token),
    acceptInvitation: token => submitAcceptInvitation(apiClient, token),
    decideDevice: (decision, userCode) => submitDeviceDecision(decision, userCode),
  };
}
