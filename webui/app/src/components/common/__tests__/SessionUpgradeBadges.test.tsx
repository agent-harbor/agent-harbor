/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it } from 'vitest';
import { cleanup, render, screen } from '@solidjs/testing-library';

import { SessionUpgradeBadges } from '@agent-harbor/webui-shared/components/common/SessionUpgradeBadges';
import { sessionUpgradeState } from '@agent-harbor/webui-shared/viewmodel/session-upgrade-state-vm';

describe('SessionUpgradeBadges', () => {
  afterEach(() => {
    cleanup();
  });

  it('shows a pending agent upgrade with its kind', () => {
    const state = sessionUpgradeState({
      status: 'running',
      agent: { version: '2.1.312' },
      agent_upgrade_pending: true,
      runner_behind: true,
    });

    render(() => <SessionUpgradeBadges state={state} />);

    const badge = screen.getByTestId('session-upgrade-state');
    expect(badge.textContent).toBe('pending agent 2.1.312→?');
    expect(badge.getAttribute('data-kind')).toBe('agent-pending');
    expect(screen.queryByTestId('session-reconnecting')).toBeNull();
  });

  it('shows reconnecting and runner behind side by side', () => {
    const state = sessionUpgradeState({
      status: 'running',
      reconnecting: true,
      runner_behind: true,
    });

    render(() => <SessionUpgradeBadges state={state} />);

    expect(screen.getByTestId('session-reconnecting').textContent).toBe('reconnecting');
    const badge = screen.getByTestId('session-upgrade-state');
    expect(badge.textContent).toBe('runner behind');
    expect(badge.getAttribute('data-kind')).toBe('runner-behind');
  });

  it('renders nothing without a state', () => {
    render(() => <SessionUpgradeBadges state={null} />);

    expect(screen.queryByTestId('session-upgrade-state')).toBeNull();
    expect(screen.queryByTestId('session-reconnecting')).toBeNull();
  });
});
