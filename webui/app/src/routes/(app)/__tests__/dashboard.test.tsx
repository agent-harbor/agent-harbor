/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';
import { MetaProvider } from '@solidjs/meta';

const createAsyncMock = vi.hoisted(() => vi.fn());

vi.mock('@solidjs/router', () => ({
  createAsync: createAsyncMock,
  useSearchParams: () => [{}],
}));

vi.mock('~/lib/api.js', () => ({
  apiClient: {
    listSessions: vi.fn(),
    listDrafts: vi.fn(),
  },
}));

import Dashboard from '../index.csr';

describe('Dashboard route', () => {
  beforeEach(() => {
    createAsyncMock.mockReset();
    createAsyncMock.mockReturnValue(() => undefined);
  });

  afterEach(() => {
    cleanup();
  });

  it('renders a loading state while session data is still pending', () => {
    render(() => (
      <MetaProvider>
        <Dashboard />
      </MetaProvider>
    ));

    expect(screen.getByTestId('dashboard-loading')).toBeTruthy();
    expect(screen.getByText('Loading sessions...')).toBeTruthy();
  });
});
