/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Settings → Telemetry (OpenTelemetry campaign M5): the tab renders live
 * export health and runs the self-test.
 *
 * The real Settings page, the real WebUI telemetry client (`~/lib/api`, with
 * its auth-aware transport), the real view model and the real panel render
 * here. Mock justification: the unit-test run has no Agent Harbor server, so
 * the test answers the two REST endpoints by stubbing the global `fetch` with
 * documents in the exact wire shape the server serves
 * (`webui-shared/viewmodel/__fixtures__/telemetry-health.ts`) and with RFC 7807
 * problem answers. Everything between `fetch` and the DOM is production code.
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor, within } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

import {
  telemetryStatusFixture,
  testExportSuccessFixture,
  unconfiguredStatusFixture,
} from '@agent-harbor/webui-shared/viewmodel/__fixtures__/telemetry-health';
import Settings from '../../../routes/(app)/settings';

interface ProblemAnswer {
  status: number;
  detail: string;
}

interface Answers {
  status: () => unknown;
  testExport?: () => unknown;
  testExportProblem?: ProblemAnswer;
}

const jsonResponse = (body: unknown, status = 200, type = 'application/json') =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': type } });

/** Answers the two telemetry endpoints; records every request. */
function stubServer(answers: Answers) {
  const requests: Array<{ url: string; method: string; body: unknown }> = [];
  let releaseTestExport: (() => void) | undefined;
  const testExportGate = new Promise<void>(resolve => {
    releaseTestExport = resolve;
  });
  vi.stubGlobal(
    'fetch',
    vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      const method = init?.method ?? 'GET';
      requests.push({ url, method, body: init?.body });
      if (url.endsWith('/telemetry/otel/status')) return jsonResponse(answers.status());
      if (url.endsWith('/telemetry/otel/test-export')) {
        await testExportGate;
        if (answers.testExportProblem) {
          const { status, detail } = answers.testExportProblem;
          return jsonResponse(
            { type: 'about:blank', title: 'Problem', status, detail },
            status,
            'application/problem+json',
          );
        }
        return jsonResponse(answers.testExport?.());
      }
      return jsonResponse({ title: 'Not Found', status: 404, detail: url }, 404);
    }),
  );
  return { requests, releaseTestExport: () => releaseTestExport?.() };
}

function renderTelemetryTab() {
  render(() => (
    <MetaProvider>
      <Settings />
    </MetaProvider>
  ));
  fireEvent.click(screen.getByRole('tab', { name: 'Telemetry' }));
}

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

describe('Settings → Telemetry', () => {
  it('renders the configured table, totals, processes and drop/stale alerts', async () => {
    stubServer({ status: telemetryStatusFixture });
    renderTelemetryTab();

    await screen.findByTestId('telemetry-processes');
    expect(screen.getByTestId('telemetry-configured-preset').textContent).toBe('langfuse');
    expect(screen.getByTestId('telemetry-configured-endpoint').textContent).toBe(
      'https://cloud.langfuse.com/api/public/otel',
    );
    expect(screen.getByTestId('telemetry-total-spans').textContent).toContain('1,991');
    expect(screen.getByTestId('telemetry-total-dropped').textContent).toContain('9');
    expect(screen.getByTestId('telemetry-total-redactions').textContent).toContain('7');
    expect(screen.getAllByTestId('telemetry-process')).toHaveLength(3);

    const alerts = screen.getAllByTestId('telemetry-alert');
    expect(alerts.map(a => a.getAttribute('data-kind'))).toEqual(['dropped', 'stale']);
    expect(alerts[0]!.textContent).toContain('LLM API proxy (pid 4242) dropped 9 items');
    expect(within(alerts[0]!).getAllByTestId('telemetry-alert-drop')[0]!.textContent).toContain(
      'queue full',
    );
  });

  it('says "not configured" when the server has no table', async () => {
    stubServer({ status: unconfiguredStatusFixture });
    renderTelemetryTab();
    expect(await screen.findByTestId('telemetry-not-configured')).toBeTruthy();
    expect(screen.getByTestId('telemetry-no-processes')).toBeTruthy();
    expect(screen.queryByTestId('telemetry-alerts')).toBeNull();
  });

  it('runs the self-test once, disabling the button meanwhile, and shows the result', async () => {
    const server = stubServer({
      status: telemetryStatusFixture,
      testExport: testExportSuccessFixture,
    });
    renderTelemetryTab();
    await screen.findByTestId('telemetry-processes');

    const button = screen.getByTestId('telemetry-test-export-button') as HTMLButtonElement;
    fireEvent.click(button);
    await waitFor(() => expect(button.disabled).toBe(true));
    fireEvent.click(button);
    server.releaseTestExport();

    const result = await screen.findByTestId('telemetry-test-export-result');
    expect(result.getAttribute('data-ok')).toBe('true');
    expect(result.textContent).toContain('3 of 3 spans exported');
    expect(result.textContent).toContain('0af7651916cd43dd8448eb211c80319c');
    expect(button.disabled).toBe(false);

    const posts = server.requests.filter(r => r.method === 'POST');
    expect(posts).toHaveLength(1);
    expect(posts[0]!.body).toBe('{"timeoutSecs":15}');
  });

  it('shows a 422 refusal with the server explanation', async () => {
    const server = stubServer({
      status: telemetryStatusFixture,
      testExportProblem: {
        status: 422,
        detail: 'environment variable LANGFUSE_SECRET_KEY is not set',
      },
    });
    server.releaseTestExport();
    renderTelemetryTab();
    await screen.findByTestId('telemetry-processes');

    fireEvent.click(screen.getByTestId('telemetry-test-export-button'));
    const error = await screen.findByTestId('telemetry-test-export-error');
    expect(error.getAttribute('data-status')).toBe('422');
    expect(error.textContent).toContain('The configured table cannot export');
    expect(error.textContent).toContain('LANGFUSE_SECRET_KEY');
  });
});
