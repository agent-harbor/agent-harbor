/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { afterEach, describe, expect, it, vi } from 'vitest';
import { cleanup, fireEvent, render, screen, waitFor } from '@solidjs/testing-library';

import type { Session, UserPreferences } from '../../../lib/api';
import { OpenInIdeButton, type OpenInIdePreferencesClient } from '../OpenInIdeButton';

function session(overrides: Partial<Session> = {}): Session {
  return {
    id: 'session-rest-m13',
    status: 'completed',
    createdAt: '2026-05-14T09:00:00Z',
    updatedAt: '2026-05-14T09:05:00Z',
    prompt: 'Open the IDE from task details',
    vcs: { repo_url: 'https://github.com/acme/repo', branch: 'main' },
    runtime: { type: 'local' },
    workspace: { snapshotProvider: 'agentharborfs', mountPath: '/workspace/Agent Harbor' },
    agent: { type: 'claude-code', version: 'latest' },
    links: {
      self: '/api/v1/sessions/session-rest-m13',
      events: '/api/v1/sessions/session-rest-m13/events',
      logs: '/api/v1/sessions/session-rest-m13/logs',
    },
    recent_events: [],
    ...overrides,
  };
}

function preferencesClient(initial: UserPreferences): OpenInIdePreferencesClient {
  return {
    getUserPreferences: vi.fn(async () => initial),
    updateUserPreferences: vi.fn(async preferences => ({ ...initial, ...preferences })),
  };
}

describe('OpenInIdeButton', () => {
  afterEach(() => {
    cleanup();
  });

  it('opens a local agent-harbor task deep link with the persisted IDE preference', async () => {
    const client = preferencesClient({ open_ide_preference: 'cursor' });
    const openExternal = vi.fn();
    render(() => (
      <OpenInIdeButton
        taskId="task-rest-m13"
        session={session()}
        platformMode="local"
        preferencesClient={client}
        openExternal={openExternal}
      />
    ));

    const select = screen.getByTestId('open-ide-preference') as HTMLSelectElement;
    await waitFor(() => expect(select.value).toBe('cursor'));

    await fireEvent.click(screen.getByTestId('open-ide-button'));

    expect(openExternal).toHaveBeenCalledTimes(1);
    const url = openExternal.mock.calls[0]![0] as string;
    expect(url.startsWith('agent-harbor://task/task-rest-m13?')).toBe(true);
    expect(url).not.toContain('/api/v1/');
    const parsed = new URL(url);
    expect(parsed.searchParams.get('ide')).toBe('cursor');
    expect(parsed.searchParams.get('session')).toBe('session-rest-m13');
    expect(parsed.searchParams.get('workspace')).toBe('/workspace/Agent Harbor');
  });

  it('asks the app for the editor when the user has none stored', async () => {
    const client = preferencesClient({});
    const openExternal = vi.fn();
    render(() => (
      <OpenInIdeButton
        taskId="task-rest-m13"
        session={session()}
        platformMode="local"
        preferencesClient={client}
        openExternal={openExternal}
      />
    ));
    await waitFor(() => expect(client.getUserPreferences).toHaveBeenCalled());

    const select = screen.getByTestId('open-ide-preference') as HTMLSelectElement;
    // The menu shows that no editor is set, so picking VS Code is a change.
    expect(select.value).toBe('');
    await fireEvent.click(screen.getByTestId('open-ide-button'));
    const first = new URL(openExternal.mock.calls[0]![0] as string);
    expect(first.searchParams.get('ide')).toBe('ask');

    // Picking an editor in the menu stores it and the link names it.
    await fireEvent.change(select, { target: { value: 'vscode' } });
    await waitFor(() =>
      expect(client.updateUserPreferences).toHaveBeenCalledWith({ open_ide_preference: 'vscode' }),
    );
    await fireEvent.click(screen.getByTestId('open-ide-button'));
    const second = new URL(openExternal.mock.calls[1]![0] as string);
    expect(second.searchParams.get('ide')).toBe('vscode');
  });

  it('shows hosted remote instructions and persists IDE changes without opening a local URL', async () => {
    const client = preferencesClient({ open_ide_preference: 'windsurf' });
    const openExternal = vi.fn();
    const copyText = vi.fn(async () => undefined);
    render(() => (
      <OpenInIdeButton
        taskId="task-rest-m13"
        session={session({
          runtime: { type: 'devcontainer' },
          workspace: {
            snapshotProvider: 'agentharborfs',
            mountPath: '/workspace/Agent Harbor',
            host: 'builder-01.example.com',
            devcontainerDetails: { name: 'agent-devcontainer' },
          },
        })}
        platformMode="hosted"
        preferencesClient={client}
        initialIdePreference="windsurf"
        autoLoadPreference={false}
        openExternal={openExternal}
        copyText={copyText}
      />
    ));

    const select = screen.getByTestId('open-ide-preference') as HTMLSelectElement;
    select.value = 'cursor';
    await fireEvent.input(select);

    await waitFor(() =>
      expect(client.updateUserPreferences).toHaveBeenCalledWith({
        open_ide_preference: 'cursor',
      }),
    );

    await fireEvent.click(screen.getByTestId('open-ide-button'));

    expect(openExternal).not.toHaveBeenCalled();
    expect(screen.getByTestId('open-ide-remote-instructions')).toBeTruthy();
    expect(screen.getByTestId('open-ide-ssh-command').textContent).toBe(
      'ssh builder-01.example.com',
    );
    expect(screen.getByTestId('open-ide-remote-command').textContent).toContain(
      "cursor --remote ssh-remote+builder-01.example.com '/workspace/Agent Harbor'",
    );
    expect(screen.getByTestId('open-ide-devcontainer-note').textContent).toContain(
      'agent-devcontainer',
    );

    await fireEvent.click(screen.getByTestId('copy-ssh-command'));
    await fireEvent.click(screen.getByTestId('copy-remote-ide-command'));

    expect(copyText).toHaveBeenNthCalledWith(1, 'ssh builder-01.example.com');
    expect(copyText).toHaveBeenNthCalledWith(
      2,
      "cursor --remote ssh-remote+builder-01.example.com '/workspace/Agent Harbor'",
    );
  });
});
