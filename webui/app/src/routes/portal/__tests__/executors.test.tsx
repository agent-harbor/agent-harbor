/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * M11: Managed Executors Page (route shell) tests.
 *
 * Exercises the thin route shell + the real `ExecutorsPage` rendered through the
 * `@agent-harbor/platform-contract/executors` seam (aliased to the platform
 * submodule in vitest.config.ts). The shell resolves the org id from the platform
 * context and injects the `apiClient`; here both are mocked so the test drives the
 * genuine load → render → action flow without a backend, mirroring the M8 billing
 * route test.
 */

import { describe, it, expect, vi, afterEach, beforeEach } from 'vitest';
import { render, screen, cleanup, waitFor, fireEvent } from '@solidjs/testing-library';
import type { MachineClass, ManagedExecutor } from '@agent-harbor/rest-client';

vi.mock('@solidjs/meta', () => ({
  Title: ({ children }: any) => <title>{children}</title>,
}));

// PlatformOnly always shows children (the `managedExecutors` capability is on).
vi.mock('~/components/platform/PlatformOnly', () => ({
  PlatformOnly: ({ children }: any) => <>{children}</>,
}));

// The shell reads orgId from usePlatform().
const platformCapabilities = vi.hoisted(() => ({
  current: {
    mode: 'hosted' as 'local' | 'self_hosted' | 'hosted',
    managedExecutors: true as boolean,
    byoExecutors: true as boolean,
  },
}));
vi.mock('~/contexts/PlatformContext', () => ({
  usePlatform: () => ({
    user: () => ({ id: 'u-1', email: 'admin@example.com', orgId: 'org-1', orgRole: 'admin' }),
    capabilities: () => platformCapabilities.current,
  }),
}));

const listMachineClasses = vi.fn();
const listExecutors = vi.fn();
const provisionExecutor = vi.fn();
const stopExecutor = vi.fn();
const startExecutor = vi.fn();
const terminateExecutor = vi.fn();
const mintByoExecutorToken = vi.fn();

vi.mock('~/lib/api', () => ({
  apiClient: {
    listMachineClasses: (...a: unknown[]) => listMachineClasses(...a),
    listExecutors: (...a: unknown[]) => listExecutors(...a),
    provisionExecutor: (...a: unknown[]) => provisionExecutor(...a),
    stopExecutor: (...a: unknown[]) => stopExecutor(...a),
    startExecutor: (...a: unknown[]) => startExecutor(...a),
    terminateExecutor: (...a: unknown[]) => terminateExecutor(...a),
    mintByoExecutorToken: (...a: unknown[]) => mintByoExecutorToken(...a),
  },
}));

import ExecutorsRoute from '../executors';

const MACHINE_CLASSES: MachineClass[] = [
  {
    id: 'standard',
    name: 'Standard',
    vcpus: 4,
    ramGb: 16,
    storageGb: 100,
    storageType: 'SSD',
    perSecondRateMicros: 139,
    availableCpuArch: ['x86_64', 'arm64'],
    availableOs: ['linux', 'windows'],
    availableRegions: ['us-east', 'eu-west'],
  },
];

// 1 hour ago → 3600 s of uptime for the running executor.
const provisionedAt = new Date(Date.now() - 3600 * 1000).toISOString();

const EXECUTORS: ManagedExecutor[] = [
  {
    id: 'exec-running',
    orgId: 'org-1',
    machineClass: 'standard',
    os: 'linux',
    cpuArch: 'x86_64',
    region: 'us-east',
    name: 'ci-runner',
    status: 'running',
    perSecondRateMicros: 139,
    createdAt: provisionedAt,
    provisionedAt,
    terminatedAt: null,
  },
  {
    id: 'exec-stopped',
    orgId: 'org-1',
    machineClass: 'standard',
    os: 'windows',
    cpuArch: 'x86_64',
    region: 'eu-west',
    name: 'staging',
    status: 'stopped',
    perSecondRateMicros: 139,
    createdAt: provisionedAt,
    provisionedAt,
    terminatedAt: null,
  },
  {
    id: 'exec-terminated',
    orgId: 'org-1',
    machineClass: 'standard',
    os: 'linux',
    cpuArch: 'x86_64',
    region: 'us-east',
    name: 'old-box',
    status: 'terminated',
    perSecondRateMicros: 139,
    createdAt: provisionedAt,
    provisionedAt,
    terminatedAt: new Date().toISOString(),
  },
];

describe('M11: Managed Executors route shell', () => {
  beforeEach(() => {
    platformCapabilities.current = {
      mode: 'hosted',
      managedExecutors: true,
      byoExecutors: true,
    };
    listMachineClasses.mockResolvedValue(MACHINE_CLASSES);
    listExecutors.mockResolvedValue(EXECUTORS);
  });

  afterEach(() => {
    cleanup();
    vi.clearAllMocks();
  });

  it('loads executors + catalog for the resolved org and renders the active tab', async () => {
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('tab-active')).toBeTruthy());

    expect(listExecutors).toHaveBeenCalledWith('org-1');
    expect(listMachineClasses).toHaveBeenCalled();

    // Active tab shows the two non-terminated executors only.
    const rows = screen.getAllByTestId('executor-row');
    expect(rows.length).toBe(2);
    expect(screen.getByText('ci-runner')).toBeTruthy();
    expect(screen.getByText('staging')).toBeTruthy();
    expect(screen.queryByText('old-box')).toBeNull();
  });

  it('connects a BYO executor when managed capacity is disabled', async () => {
    platformCapabilities.current = {
      mode: 'hosted',
      managedExecutors: false,
      byoExecutors: true,
    };
    mintByoExecutorToken.mockResolvedValue({
      executor_id: 'byo-0123456789abcdef-workstation',
      bootstrap_token: 'single-use-secret',
      expires_at_unix: Math.floor(Date.now() / 1000) + 600,
      fleet_url: 'https://exec.agent-harbor.com:443',
    });

    render(() => <ExecutorsRoute />);
    expect(screen.getByTestId('byo-executor-connect')).toBeTruthy();
    expect(screen.queryByTestId('provision-button')).toBeNull();
    expect(listExecutors).not.toHaveBeenCalled();

    await fireEvent.input(screen.getByTestId('byo-executor-name'), {
      target: { value: 'workstation' },
    });
    await fireEvent.click(screen.getByTestId('byo-create-token'));
    await waitFor(() => expect(mintByoExecutorToken).toHaveBeenCalled());

    const command = screen.getByTestId('byo-install-command').textContent ?? '';
    expect(command).toContain("'byo-0123456789abcdef-workstation'");
    expect(command).toContain("'https://exec.agent-harbor.com:443'");
    expect(command).not.toContain('single-use-secret');
  });

  it('renders status badges and cost = uptime × per-second rate', async () => {
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('tab-active')).toBeTruthy());

    const statuses = screen.getAllByTestId('executor-status').map(s => s.textContent);
    expect(statuses).toContain('Running');
    expect(statuses).toContain('Stopped');

    // 3600 s × 139 µ$/s = 500_400 µ$ ≈ $0.50.
    const costs = screen.getAllByTestId('executor-cost').map(c => c.textContent);
    expect(costs[0]).toBe('$0.50');
  });

  it('shows the History tab with terminated executors only', async () => {
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('tab-history')).toBeTruthy());

    await fireEvent.click(screen.getByTestId('tab-history'));
    const rows = screen.getAllByTestId('executor-row');
    expect(rows.length).toBe(1);
    expect(screen.getByText('old-box')).toBeTruthy();
  });

  it('exposes start/stop/terminate actions per status', async () => {
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('tab-active')).toBeTruthy());

    // Running executor exposes Stop; stopped executor exposes Start; both
    // expose Terminate.
    expect(screen.getAllByTestId('executor-stop-button').length).toBe(1);
    expect(screen.getAllByTestId('executor-start-button').length).toBe(1);
    expect(screen.getAllByTestId('executor-terminate-button').length).toBe(2);
  });

  it('calls stopExecutor and re-lists when Stop is clicked', async () => {
    stopExecutor.mockResolvedValue(undefined);
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('tab-active')).toBeTruthy());

    await fireEvent.click(screen.getByTestId('executor-stop-button'));
    await waitFor(() => expect(stopExecutor).toHaveBeenCalledWith('org-1', 'exec-running'));
    // The action triggers a refresh re-list.
    await waitFor(() => expect(listExecutors).toHaveBeenCalledTimes(2));
  });

  it('opens the provision modal and submits a provision request', async () => {
    provisionExecutor.mockResolvedValue({
      id: 'exec-new',
      orgId: 'org-1',
      machineClass: 'standard',
      os: 'linux',
      cpuArch: 'x86_64',
      region: 'us-east',
      name: 'fresh',
      status: 'running',
      perSecondRateMicros: 139,
      createdAt: new Date().toISOString(),
      provisionedAt: new Date().toISOString(),
      terminatedAt: null,
    } satisfies ManagedExecutor);

    render(() => <ExecutorsRoute />);
    // Wait for the catalog to load so the modal's class options are populated.
    await waitFor(() => expect(screen.getByTestId('tab-active')).toBeTruthy());

    await fireEvent.click(screen.getByTestId('provision-button'));
    expect(screen.getByTestId('provision-modal')).toBeTruthy();

    const mcSelect = screen.getByTestId('provision-machine-class') as HTMLSelectElement;
    await waitFor(() => expect(mcSelect.options.length).toBeGreaterThan(1));
    await fireEvent.change(mcSelect, { target: { value: 'standard' } });
    // Selecting the class enables the OS/region selects (driven by its catalog).
    const osSelect = screen.getByTestId('provision-os') as HTMLSelectElement;
    await waitFor(() => expect(osSelect.disabled).toBe(false));
    await fireEvent.change(osSelect, { target: { value: 'linux' } });
    const regionSelect = screen.getByTestId('provision-region') as HTMLSelectElement;
    await fireEvent.change(regionSelect, { target: { value: 'us-east' } });
    // Ensure the controlled signals reflect the selections before submitting.
    await waitFor(() => expect(osSelect.value).toBe('linux'));
    await waitFor(() => expect(regionSelect.value).toBe('us-east'));

    await fireEvent.click(screen.getByTestId('provision-submit'));

    await waitFor(() =>
      expect(provisionExecutor).toHaveBeenCalledWith('org-1', {
        machineClass: 'standard',
        os: 'linux',
        region: 'us-east',
      }),
    );
  });

  it('blocks submit and shows validation errors when fields are empty', async () => {
    render(() => <ExecutorsRoute />);
    await waitFor(() => expect(screen.getByTestId('provision-button')).toBeTruthy());

    await fireEvent.click(screen.getByTestId('provision-button'));
    await fireEvent.click(screen.getByTestId('provision-submit'));

    expect(screen.getByTestId('error-machineClass')).toBeTruthy();
    expect(provisionExecutor).not.toHaveBeenCalled();
  });
});
