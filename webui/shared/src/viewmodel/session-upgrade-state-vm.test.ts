/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';

import { sessionUpgradeState, type SessionUpgradeInput } from './session-upgrade-state-vm';

const running = (overrides: Partial<SessionUpgradeInput> = {}): SessionUpgradeInput => ({
  status: 'running',
  agent: { version: '2.1.312' },
  ...overrides,
});

describe('sessionUpgradeState', () => {
  it('says nothing for a running session with no mark', () => {
    expect(sessionUpgradeState(running())).toBeNull();
  });

  it('reads an agent upgrade pending with the reported version and no new one', () => {
    expect(sessionUpgradeState(running({ agent_upgrade_pending: true }))).toEqual({
      reconnecting: false,
      upgrade: { kind: 'agent-pending', label: 'pending agent 2.1.312→?' },
    });
  });

  it('reads ? for a version the session did not report, or reported as a stand-in', () => {
    for (const version of [undefined, '', '  ', 'latest', 'Default', 'unknown']) {
      const state = sessionUpgradeState(
        running({ agent: { version }, agent_upgrade_pending: true }),
      );
      expect(state?.upgrade?.label).toBe('pending agent ?→?');
    }
  });

  it('reads runner behind when no agent upgrade is pending', () => {
    expect(sessionUpgradeState(running({ runner_behind: true }))?.upgrade).toEqual({
      kind: 'runner-behind',
      label: 'runner behind',
    });
  });

  it('shows the agent upgrade, not runner behind, when both are marked', () => {
    const state = sessionUpgradeState(
      running({ runner_behind: true, agent_upgrade_pending: true }),
    );
    expect(state?.upgrade?.kind).toBe('agent-pending');
  });

  it('reads reconnecting beside an upgrade state', () => {
    expect(sessionUpgradeState(running({ reconnecting: true }))).toEqual({ reconnecting: true });
    expect(sessionUpgradeState(running({ reconnecting: true, runner_behind: true }))).toEqual({
      reconnecting: true,
      upgrade: { kind: 'runner-behind', label: 'runner behind' },
    });
  });

  it('marks nothing on a session that is not running', () => {
    for (const status of ['completed', 'stopped', 'failed', 'paused', 'provisioning']) {
      expect(
        sessionUpgradeState(
          running({ status, reconnecting: true, runner_behind: true, agent_upgrade_pending: true }),
        ),
      ).toBeNull();
    }
  });
});
