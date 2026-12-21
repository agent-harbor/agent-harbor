/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The `/calls/{id}` page's live services: the shell's calls and the hub's
 * call records (`GET /api/v1/voice/call-records`), read again every 3 s while
 * the call is not over.
 */

import { useShellCalls } from '../../components/calls/shell-calls';
import { apiClient } from '../../lib/api';
import type { CallPageServices } from './call-page-vm';

export function createLiveCallPageServices(): CallPageServices {
  return {
    shell: useShellCalls(),
    records: { list: () => apiClient.listVoiceCallRecords() },
    verdicts: {
      answer: (callId, n, action, text, revision) =>
        apiClient.answerVoiceCallVerdict(callId, n, action, text, revision).then(() => undefined),
    },
    pollMs: 3000,
  };
}
