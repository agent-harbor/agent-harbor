/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Plugin-Framework viewer→tenant client wiring: the WebUI plugin surfaces derive
 * the tenant from the authenticated viewer (the `tenantId` from
 * `/api/v1/user/me`) and send it on the SSE subscription — as a `?tenant=<...>`
 * query param plus `withCredentials: true` so the same-origin session cookie
 * reaches the server for its authorization check. When the viewer's tenant is
 * unknown nothing is appended and credentials stay off (the single-tenant default
 * path, unchanged). The literal `tenant` values below are opaque identifiers; the
 * component treats the prop as an opaque string.
 *
 * These mount the REAL components and inspect the REAL `EventSource` the runtime
 * opens (via a global stub), plus the shared `withTenantParam` URL builder.
 */

import { describe, it, expect, afterEach, beforeEach, vi } from 'vitest';
import { render, cleanup } from '@solidjs/testing-library';

import LivePluginPanels from '../LivePluginPanels';
import LivePluginInbox from '../LivePluginInbox';
import LivePluginActivity from '../LivePluginActivity';
import { withTenantParam } from '../tenant';

/** A captured `EventSource` construction. */
interface OpenedSource {
  url: string;
  withCredentials: boolean;
}

let opened: OpenedSource[] = [];

/** A minimal `EventSource` stub that records how each stream was opened. jsdom
 * provides none, so the component's `typeof EventSource` guard needs this too. */
class FakeEventSource {
  url: string;
  withCredentials: boolean;
  constructor(url: string, init?: EventSourceInit) {
    this.url = url;
    this.withCredentials = Boolean(init?.withCredentials);
    opened.push({ url: this.url, withCredentials: this.withCredentials });
  }
  addEventListener(): void {}
  close(): void {}
}

beforeEach(() => {
  opened = [];
  (globalThis as unknown as { EventSource: unknown }).EventSource =
    FakeEventSource as unknown as typeof EventSource;
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

describe('withTenantParam', () => {
  it('appends ?tenant to a relative URL', () => {
    expect(withTenantParam('/api/v1/plugin/frames', 'org-1')).toBe(
      '/api/v1/plugin/frames?tenant=org-1',
    );
  });

  it('preserves an existing query string on a relative URL', () => {
    expect(withTenantParam('/api/v1/plugin/frames?foo=bar', 'org-1')).toBe(
      '/api/v1/plugin/frames?foo=bar&tenant=org-1',
    );
  });

  it('appends ?tenant to an absolute URL', () => {
    expect(withTenantParam('http://host:9000/api/v1/plugin/frames', 'org-1')).toBe(
      'http://host:9000/api/v1/plugin/frames?tenant=org-1',
    );
  });

  it('returns the URL unchanged when the tenant is absent or empty', () => {
    expect(withTenantParam('/api/v1/plugin/frames', undefined)).toBe('/api/v1/plugin/frames');
    expect(withTenantParam('/api/v1/plugin/frames', '')).toBe('/api/v1/plugin/frames');
  });
});

describe('LivePluginPanels tenant wiring', () => {
  it('sends ?tenant and withCredentials when the viewer org is known', () => {
    render(() => (
      <LivePluginPanels
        framesUrl="/api/v1/plugin/frames"
        eventsUrl="/api/v1/plugin/events"
        scopes={[{ tier: 'global', label: 'Global' }]}
        tenant="org-42"
      />
    ));
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/frames?tenant=org-42');
    expect(opened[0]!.withCredentials).toBe(true);
  });

  it('omits the tenant param and credentials when the org is absent', () => {
    render(() => (
      <LivePluginPanels
        framesUrl="/api/v1/plugin/frames"
        eventsUrl="/api/v1/plugin/events"
        scopes={[{ tier: 'global', label: 'Global' }]}
      />
    ));
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/frames');
    expect(opened[0]!.withCredentials).toBe(false);
  });
});

describe('LivePluginInbox tenant wiring', () => {
  it('sends ?tenant and withCredentials when the viewer org is known', () => {
    render(() => (
      <LivePluginInbox
        inboxUrl="/api/v1/plugin/inbox"
        eventsUrl="/api/v1/plugin/events"
        tenant="org-42"
      />
    ));
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/inbox?tenant=org-42');
    expect(opened[0]!.withCredentials).toBe(true);
  });

  it('omits the tenant param and credentials when the org is absent', () => {
    render(() => (
      <LivePluginInbox inboxUrl="/api/v1/plugin/inbox" eventsUrl="/api/v1/plugin/events" />
    ));
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/inbox');
    expect(opened[0]!.withCredentials).toBe(false);
  });
});

describe('LivePluginActivity tenant wiring', () => {
  it('sends ?tenant and withCredentials when the viewer org is known', () => {
    render(() => <LivePluginActivity activityUrl="/api/v1/plugin/activity" tenant="org-42" />);
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/activity?tenant=org-42');
    expect(opened[0]!.withCredentials).toBe(true);
  });

  it('omits the tenant param and credentials when the org is absent', () => {
    render(() => <LivePluginActivity activityUrl="/api/v1/plugin/activity" />);
    expect(opened).toHaveLength(1);
    expect(opened[0]!.url).toBe('/api/v1/plugin/activity');
    expect(opened[0]!.withCredentials).toBe(false);
  });
});
