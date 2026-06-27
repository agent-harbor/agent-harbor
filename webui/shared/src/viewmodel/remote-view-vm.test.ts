/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import type { RemoteViewStatusResponse } from '@agent-harbor/rest-client';
import {
  getRemoteViewStatusColor,
  getRemoteViewStatusLabel,
  getRemoteViewViewerSummary,
  isRemoteViewActive,
} from './remote-view-vm';

const connected: RemoteViewStatusResponse = {
  active: true,
  provider: 'wayvnc',
  state: 'running',
  viewerCount: 2,
  webClientUrl: 'http://host:6080/vnc.html?autoconnect=1&resize=remote',
};

const starting: RemoteViewStatusResponse = {
  active: true,
  provider: 'wayvnc',
  state: 'starting',
  viewerCount: 0,
};

const inactive: RemoteViewStatusResponse = {
  active: false,
  viewerCount: 0,
};

describe('isRemoteViewActive', () => {
  it('is true only when active and a web client URL is present', () => {
    expect(isRemoteViewActive(connected)).toBe(true);
  });

  it('is false when active but no viewer URL yet', () => {
    expect(isRemoteViewActive(starting)).toBe(false);
  });

  it('is false when inactive', () => {
    expect(isRemoteViewActive(inactive)).toBe(false);
  });

  it('is false when status is undefined (loading)', () => {
    expect(isRemoteViewActive(undefined)).toBe(false);
  });

  it('is false when the web client URL is an empty string', () => {
    expect(isRemoteViewActive({ active: true, viewerCount: 1, webClientUrl: '' })).toBe(false);
  });
});

describe('getRemoteViewStatusLabel', () => {
  it('reports Connected when embeddable', () => {
    expect(getRemoteViewStatusLabel(connected)).toBe('Connected');
  });

  it('reports Starting… when active but not yet embeddable', () => {
    expect(getRemoteViewStatusLabel(starting)).toBe('Starting…');
  });

  it('reports Inactive when inactive or loading', () => {
    expect(getRemoteViewStatusLabel(inactive)).toBe('Inactive');
    expect(getRemoteViewStatusLabel(undefined)).toBe('Inactive');
  });
});

describe('getRemoteViewStatusColor', () => {
  it('maps embeddable to success', () => {
    expect(getRemoteViewStatusColor(connected)).toBe('success');
  });

  it('maps starting to warning', () => {
    expect(getRemoteViewStatusColor(starting)).toBe('warning');
  });

  it('maps inactive/loading to muted', () => {
    expect(getRemoteViewStatusColor(inactive)).toBe('muted');
    expect(getRemoteViewStatusColor(undefined)).toBe('muted');
  });
});

describe('getRemoteViewViewerSummary', () => {
  it('pluralizes the viewer count', () => {
    expect(getRemoteViewViewerSummary(connected)).toBe('2 viewers');
    expect(getRemoteViewViewerSummary({ active: true, viewerCount: 1 })).toBe('1 viewer');
  });

  it('reports No viewers for zero or loading', () => {
    expect(getRemoteViewViewerSummary(starting)).toBe('No viewers');
    expect(getRemoteViewViewerSummary(undefined)).toBe('No viewers');
  });
});
