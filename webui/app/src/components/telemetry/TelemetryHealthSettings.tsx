/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Telemetry: live OpenTelemetry export health (OpenTelemetry
 * campaign M5).
 *
 * Wires the export-health REST client into the shared, pure
 * `TelemetryHealthPanel`: polls `GET /api/v1/telemetry/otel/status` every
 * {@link TELEMETRY_HEALTH_POLL_MS} while the tab is shown (and slowly while the
 * browser tab is hidden), and runs the `POST …/test-export` self-test on
 * request. The Settings page mounts this only while the Telemetry tab is
 * active, so leaving the tab stops the poll.
 *
 * Polling stops for good on an answer that a re-read cannot change (403 not a
 * host administrator, 404 an older server without the endpoint); a transient
 * failure keeps the last good view on screen beside the error.
 */

import { createSignal, onCleanup, onMount } from 'solid-js';

import { TelemetryHealthPanel } from '@agent-harbor/webui-shared/components/telemetry/TelemetryHealthPanel';
import type { TelemetryHealthClient } from '@agent-harbor/webui-shared/services/telemetry-health-client';
import {
  buildTelemetryHealthView,
  describeTelemetryError,
  describeTestExportResult,
  TELEMETRY_HEALTH_POLL_MS,
  TEST_EXPORT_TIMEOUT_SECS,
  type TelemetryErrorView,
  type TelemetryHealthView,
  type TestExportState,
} from '@agent-harbor/webui-shared/viewmodel/telemetry-health-vm';
import { telemetryHealthClient } from '~/lib/api';
import { POLL_HIDDEN_MS, startBackedOffPoll, type BackedOffPoll } from '~/lib/backed-off-poll';

export interface TelemetryHealthSettingsProps {
  /** The REST client; defaults to the WebUI's. Tests pass their own. */
  client?: Pick<TelemetryHealthClient, 'getStatus' | 'runTestExport'>;
  /** The viewer's clock (ms); defaults to `Date.now`. */
  now?: () => number;
}

export function TelemetryHealthSettings(props: TelemetryHealthSettingsProps) {
  const client = () => props.client ?? telemetryHealthClient;
  const now = () => (props.now ?? Date.now)();

  const [view, setView] = createSignal<TelemetryHealthView | null>(null);
  const [statusError, setStatusError] = createSignal<TelemetryErrorView | null>(null);
  const [testExport, setTestExport] = createSignal<TestExportState>({ phase: 'idle' });

  let poller: BackedOffPoll | undefined;
  let disposed = false;

  onMount(() => {
    poller = startBackedOffPoll({
      poll: async () => {
        try {
          const status = await client().getStatus();
          if (disposed) return 'gone';
          setView(buildTelemetryHealthView(status, now()));
          setStatusError(null);
          // Health is live data: keep the steady cadence rather than backing off.
          return 'busy';
        } catch (error) {
          if (disposed) return 'gone';
          const described = describeTelemetryError(error, 'status');
          setStatusError(described);
          // `gone` parks the poll: authorization and a missing endpoint do not
          // change by asking again.
          return described.retryable ? 'quiet' : 'gone';
        }
      },
      activeMs: TELEMETRY_HEALTH_POLL_MS,
      idleMs: TELEMETRY_HEALTH_POLL_MS,
      hiddenMs: POLL_HIDDEN_MS,
    });
  });

  onCleanup(() => {
    disposed = true;
    poller?.stop();
  });

  const runTestExport = async () => {
    if (testExport().phase === 'running') return;
    setTestExport({ phase: 'running' });
    try {
      const result = await client().runTestExport({ timeoutSecs: TEST_EXPORT_TIMEOUT_SECS });
      if (disposed) return;
      setTestExport({ phase: 'done', result: describeTestExportResult(result) });
    } catch (error) {
      if (disposed) return;
      setTestExport({ phase: 'failed', error: describeTelemetryError(error, 'test-export') });
    }
    // The self-test reports itself as a process; show the new counters now.
    poller?.pollNow();
  };

  return (
    <TelemetryHealthPanel
      view={view()}
      statusError={statusError()}
      testExport={testExport()}
      onRunTestExport={() => void runTestExport()}
    />
  );
}
