/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { createSignal } from 'solid-js';
import type { Meta, StoryObj } from 'storybook-solidjs-vite';
import { expect, userEvent, within } from 'storybook/test';

import type { Session } from '../../lib/api';
import { OpenInIdeButton, type OpenInIdePreferencesClient } from './OpenInIdeButton';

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

const preferencesClient: OpenInIdePreferencesClient = {
  getUserPreferences: async () => ({ open_ide_preference: 'vscode' }),
  updateUserPreferences: async preferences => ({
    open_ide_preference: preferences.open_ide_preference ?? 'vscode',
  }),
};

function OpenIdeModesStory() {
  const [localUrl, setLocalUrl] = createSignal('');

  return (
    <div class="grid min-w-[720px] gap-4 bg-surface-page p-6 text-primary">
      <div
        class="flex items-center justify-between rounded border border-bdr bg-surface-card p-3"
        data-testid="story-open-ide-local-section"
      >
        <div class="text-xs text-muted">Local</div>
        <OpenInIdeButton
          taskId="task-rest-m13"
          session={session()}
          platformMode="local"
          initialIdePreference="cursor"
          autoLoadPreference={false}
          preferencesClient={preferencesClient}
          openExternal={setLocalUrl}
          controlId="story-local-open-ide-preference"
        />
        <output class="sr-only" data-testid="storybook-open-ide-url">
          {localUrl()}
        </output>
      </div>

      <div
        class="flex items-center justify-between rounded border border-bdr bg-surface-card p-3"
        data-testid="story-open-ide-remote-section"
      >
        <div class="text-xs text-muted">Hosted</div>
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
          initialIdePreference="vscode"
          autoLoadPreference={false}
          preferencesClient={preferencesClient}
          copyText={() => undefined}
          controlId="story-hosted-open-ide-preference"
        />
      </div>
    </div>
  );
}

export default {
  title: 'Components/TaskDetails/OpenInIdeButton',
  component: OpenIdeModesStory,
  parameters: {
    layout: 'fullscreen',
  },
} satisfies Meta<typeof OpenIdeModesStory>;

type Story = StoryObj<typeof OpenIdeModesStory>;

export const StoryTaskDetailsOpenIdeLocalAndRemote: Story = {
  name: 'story_task_details_open_ide_local_and_remote',
  tags: ['rest-m13'],
  play: async ({ canvasElement }) => {
    const canvas = within(canvasElement);
    const localSection = canvas.getByTestId('story-open-ide-local-section');
    await userEvent.click(within(localSection).getByTestId('open-ide-button'));
    await expect(canvas.getByTestId('storybook-open-ide-url')).toHaveTextContent(
      'agent-harbor://task/task-rest-m13',
    );

    const remoteSection = canvas.getByTestId('story-open-ide-remote-section');
    await userEvent.click(within(remoteSection).getByTestId('open-ide-button'));
    await expect(within(remoteSection).getByTestId('open-ide-remote-instructions')).toBeVisible();
    await expect(within(remoteSection).getByTestId('open-ide-ssh-command')).toHaveTextContent(
      'ssh builder-01.example.com',
    );
    await expect(within(remoteSection).getByTestId('open-ide-remote-command')).toHaveTextContent(
      "code --remote ssh-remote+builder-01.example.com '/workspace/Agent Harbor'",
    );
  },
};
