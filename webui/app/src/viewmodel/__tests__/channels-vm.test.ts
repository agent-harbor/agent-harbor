/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Channels ViewModel Tests
 *
 * Pure unit tests for channels-vm helper functions.
 * No browser, DOM, or SolidJS needed.
 */

import { describe, it, expect } from 'vitest';
import {
  getChannelIcon,
  getChannelStatusColor,
  getChannelStatusLabel,
  formatLastUsed,
  validateChannelConfig,
} from '@agent-harbor/webui-shared/viewmodel/channels-vm';

// =============================================================================
// getChannelIcon
// =============================================================================

describe('getChannelIcon', () => {
  it('returns icon for slack', () => {
    expect(getChannelIcon('slack')).toBe('message-square');
  });

  it('returns icon for email', () => {
    expect(getChannelIcon('email')).toBe('mail');
  });

  it('returns icon for webhook', () => {
    expect(getChannelIcon('webhook')).toBe('webhook');
  });

  it('returns icon for desktop', () => {
    expect(getChannelIcon('desktop')).toBe('monitor');
  });
});

// =============================================================================
// getChannelStatusColor
// =============================================================================

describe('getChannelStatusColor', () => {
  it('returns color for connected', () => {
    expect(getChannelStatusColor('connected')).toBe('green');
  });

  it('returns color for disconnected', () => {
    expect(getChannelStatusColor('disconnected')).toBe('gray');
  });

  it('returns color for error', () => {
    expect(getChannelStatusColor('error')).toBe('red');
  });
});

// =============================================================================
// getChannelStatusLabel
// =============================================================================

describe('getChannelStatusLabel', () => {
  it('returns label for connected', () => {
    expect(getChannelStatusLabel('connected')).toBe('Connected');
  });

  it('returns label for disconnected', () => {
    expect(getChannelStatusLabel('disconnected')).toBe('Disconnected');
  });

  it('returns label for error', () => {
    expect(getChannelStatusLabel('error')).toBe('Error');
  });
});

// =============================================================================
// formatLastUsed
// =============================================================================

describe('formatLastUsed', () => {
  const now = new Date('2026-04-16T12:00:00Z');

  it('returns "Never" for undefined', () => {
    expect(formatLastUsed(undefined, now)).toBe('Never');
  });

  it('returns minutes ago for less than 1 hour', () => {
    expect(formatLastUsed('2026-04-16T11:30:00Z', now)).toBe('30m ago');
  });

  it('returns hours ago for less than 24 hours', () => {
    expect(formatLastUsed('2026-04-16T06:00:00Z', now)).toBe('6h ago');
  });

  it('returns days ago for less than 7 days', () => {
    expect(formatLastUsed('2026-04-14T12:00:00Z', now)).toBe('2d ago');
  });

  it('returns date for 7 or more days', () => {
    const result = formatLastUsed('2026-04-01T12:00:00Z', now);
    expect(result).toContain('Apr');
    expect(result).toContain('1');
  });

  it('returns "0m ago" for just now', () => {
    expect(formatLastUsed('2026-04-16T12:00:00Z', now)).toBe('0m ago');
  });
});

// =============================================================================
// validateChannelConfig
// =============================================================================

describe('validateChannelConfig', () => {
  it('returns errors for slack without webhookUrl and channel', () => {
    const errors = validateChannelConfig('slack', {});
    expect(errors).toContain('Webhook URL is required');
    expect(errors).toContain('Channel name is required');
  });

  it('returns no errors for valid slack config', () => {
    const errors = validateChannelConfig('slack', {
      webhookUrl: 'https://hooks.slack.com/services/xxx',
      channel: '#engineering',
    });
    expect(errors).toEqual([]);
  });

  it('returns error for email without address', () => {
    const errors = validateChannelConfig('email', {});
    expect(errors).toContain('Email address is required');
  });

  it('returns no errors for valid email config', () => {
    const errors = validateChannelConfig('email', { address: 'team@example.com' });
    expect(errors).toEqual([]);
  });

  it('returns error for webhook without url', () => {
    const errors = validateChannelConfig('webhook', {});
    expect(errors).toContain('URL is required');
  });

  it('returns no errors for valid webhook config', () => {
    const errors = validateChannelConfig('webhook', { url: 'https://example.com/hook' });
    expect(errors).toEqual([]);
  });

  it('returns no errors for desktop (no config needed)', () => {
    const errors = validateChannelConfig('desktop', {});
    expect(errors).toEqual([]);
  });

  it('treats whitespace-only values as empty', () => {
    const errors = validateChannelConfig('email', { address: '   ' });
    expect(errors).toContain('Email address is required');
  });
});
