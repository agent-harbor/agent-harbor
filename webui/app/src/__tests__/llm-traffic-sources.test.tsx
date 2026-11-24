/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The task page's "LLM traffic" button and the traffic page's empty state
 * under the traffic-sources availability report
 * (`specs/LLM-Traffic-Sources.md` LTS-AREQ1, LTS-AREQ2).
 *
 * The availability objects are the wire model the server serves (the Rust
 * `ah-llm-traffic` crate's `TrafficAvailability`). No network: the button is
 * given a loader that resolves or rejects as each case needs, which is its
 * real seam (the page passes `apiClient.getLlmTrafficAvailability`).
 */

import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';
import { afterEach, describe, expect, it } from 'vitest';

import type { LlmTrafficAvailability, LlmTrafficList } from '@agent-harbor/rest-client';
import { LlmTrafficButton } from '~/components/llm-traffic/LlmTrafficButton';
import { LlmTrafficView } from '~/components/llm-traffic/LlmTrafficView';
import { trafficButtonState, trafficEmptyState, tunnelPanel } from '~/viewmodel/llm-traffic-vm';

function availability(
  state: LlmTrafficAvailability['state'],
  reason: string,
  detail: string,
): LlmTrafficAvailability {
  return {
    state,
    reason,
    detail,
    sources: [
      { kind: 'session-events', state: state === 'none' ? 'off' : 'empty', records: 0 },
      {
        kind: 'proxy-capture',
        state: state === 'unknown' ? 'unreachable' : 'not-applicable',
        records: 0,
        ...(state === 'unknown' ? { reason: 'proxy_log_unreachable' } : {}),
      },
      { kind: 'relay-tunnels', state: 'not-applicable', records: 0 },
    ],
  };
}

const OFF = availability(
  'none',
  'recording_off',
  'Monitoring was disabled for this session, so no LLM traffic was recorded.',
);
const UNREACHABLE = availability(
  'unknown',
  'source_unreachable',
  "Nothing was read from the remote LLM proxy's capture log (connection refused).",
);
const METADATA = availability('metadata', 'proxy_metadata_only', 'The proxy logged 3 requests.');
const BODIES = availability('bodies', 'captured', 'Bodies were captured for 2 exchanges.');

afterEach(cleanup);

describe('llm traffic button is gray with a tooltip only when nothing exists', () => {
  it('derives the state from the availability report', () => {
    expect(trafficButtonState({ status: 'ready', availability: OFF })).toEqual({
      disabled: true,
      tooltip: OFF.detail,
    });
    for (const report of [UNREACHABLE, METADATA, BODIES]) {
      expect(trafficButtonState({ status: 'ready', availability: report }).disabled).toBe(false);
    }
    // A check in flight, or one that failed, never hides traffic.
    expect(trafficButtonState({ status: 'loading' }).disabled).toBe(false);
    expect(trafficButtonState({ status: 'failed' }).disabled).toBe(false);
  });

  it('renders a disabled button whose tooltip explains, and a click shows it', async () => {
    render(() => <LlmTrafficButton sessionId="s-1" loadAvailability={async () => OFF} />);
    // The link is replaced by the disabled control once the check settles.
    await waitFor(() =>
      expect(screen.getByTestId('llm-traffic-link').getAttribute('aria-disabled')).toBe('true'),
    );
    const button = screen.getByTestId('llm-traffic-link');
    expect(button.getAttribute('aria-disabled')).toBe('true');
    expect(button.getAttribute('title')).toBe(OFF.detail);
    expect(button.hasAttribute('href')).toBe(false);
    // A browser click: mousedown focuses the control, then the click lands.
    fireEvent.pointerDown(button);
    fireEvent.focus(button);
    fireEvent.click(button);
    expect((await screen.findByRole('tooltip')).textContent).toContain('Monitoring was disabled');
    // A click alone (no focus first) shows it too, and a second keeps it.
    fireEvent.blur(button);
    expect(screen.queryByRole('tooltip')).toBeNull();
    fireEvent.click(button);
    fireEvent.click(button);
    expect(screen.getByRole('tooltip').textContent).toContain('Monitoring was disabled');
  });

  it('stays a link for unknown, metadata and bodies, and while the check runs', async () => {
    for (const report of [UNREACHABLE, METADATA, BODIES]) {
      render(() => <LlmTrafficButton sessionId="s-1" loadAvailability={async () => report} />);
      await new Promise(resolve => setTimeout(resolve, 0));
      const link = screen.getByTestId('llm-traffic-link');
      expect(link.getAttribute('aria-disabled')).not.toBe('true');
      expect(link.getAttribute('href')).toBe('/traffic/s-1');
      cleanup();
    }
    render(() => (
      <LlmTrafficButton sessionId="s-2" loadAvailability={() => new Promise(() => {})} />
    ));
    expect(screen.getByTestId('llm-traffic-link').getAttribute('href')).toBe('/traffic/s-2');
    cleanup();
    render(() => (
      <LlmTrafficButton
        sessionId="s-3"
        loadAvailability={() => Promise.reject(new Error('offline'))}
      />
    ));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(screen.getByTestId('llm-traffic-link').getAttribute('href')).toBe('/traffic/s-3');
  });
});

describe('llm traffic page never says no traffic unless availability is none', () => {
  it('words the empty state from the availability report', () => {
    expect(trafficEmptyState(OFF).noTraffic).toBe(true);
    for (const report of [UNREACHABLE, METADATA, BODIES, undefined]) {
      const empty = trafficEmptyState(report);
      expect(empty.noTraffic).toBe(false);
      expect(empty.message).not.toMatch(/no llm traffic/i);
    }
    expect(trafficEmptyState(UNREACHABLE).sources).toEqual([
      "remote LLM proxy's capture log: unreachable (proxy_log_unreachable)",
    ]);
  });

  it('renders the unreachable source instead of claiming none', () => {
    const list: LlmTrafficList = {
      sessionId: 's-1',
      captured: false,
      exchanges: [],
      threads: [],
      links: {},
      availability: UNREACHABLE,
    };
    render(() => (
      <LlmTrafficView
        sessionId="s-1"
        list={list}
        loadError={undefined}
        onRetryLoad={() => {}}
        qMatches={null}
        query=""
        onQuery={() => {}}
        selectedId={undefined}
        onSelect={() => {}}
        detail={undefined}
        detailLoading={false}
        detailError={undefined}
        onRetryDetail={() => {}}
        previous={undefined}
        compare={undefined}
        compareLoading={false}
        comparePicked={false}
        onCompare={() => {}}
        live={false}
        follow={false}
        onFollow={() => {}}
        newCount={0}
        harUrl="#"
        jsonlUrl="#"
        onCopy={() => {}}
      />
    ));
    const list_ = screen.getByTestId('llm-traffic-empty');
    expect(list_.textContent).not.toMatch(/no llm traffic/i);
    expect(list_.textContent).toContain('connection refused');
    expect(list_.textContent).toContain('unreachable');
  });
});

describe('the Connections panel (LTS-AREQ4)', () => {
  it('lists the relay tunnels, refusals first', () => {
    const panel = tunnelPanel([
      {
        seq: 1,
        atMs: 1,
        method: 'CONNECT',
        target: 'a:443',
        route: 'remote_proxy',
        refused: false,
        status: 200,
      },
      {
        seq: 2,
        atMs: 2,
        method: 'CONNECT',
        target: 'b:443',
        route: 'device',
        refused: true,
        status: 502,
        code: 'remote_relay_tunnel_failed',
      },
    ]);
    expect(panel?.opened).toBe(1);
    expect(panel?.refused).toBe(1);
    expect(panel?.rows.map(row => row.target)).toEqual(['b:443', 'a:443']);
    expect(tunnelPanel([])).toBeNull();
    expect(tunnelPanel(undefined)).toBeNull();
  });
});
