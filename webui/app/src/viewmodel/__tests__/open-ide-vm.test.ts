/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it } from 'vitest';
import {
  OpenIdeDeepLinkError,
  buildOpenIdeTaskUrl,
  buildRemoteIdeInstructions,
  normalizeOpenIdePreference,
} from '@agent-harbor/webui-shared/viewmodel/open-ide-vm';

describe('test_open_ide_deep_link_synthesis', () => {
  it('builds local task URLs with supported IDE and workspace hints', () => {
    const url = buildOpenIdeTaskUrl({
      taskId: 'task-rest-m13',
      sessionId: 'session-rest-m13',
      idePreference: 'cursor',
      workspace: {
        mountPath: '/Users/zahary/Agent Harbor',
      },
    });

    expect(url.startsWith('agent-harbor://task/task-rest-m13?')).toBe(true);
    expect(url).not.toContain('agent-harbor://fs');

    const parsed = new URL(url);
    expect(parsed.protocol).toBe('agent-harbor:');
    expect(parsed.host).toBe('task');
    expect(parsed.pathname).toBe('/task-rest-m13');
    expect(parsed.searchParams.get('ide')).toBe('cursor');
    expect(parsed.searchParams.get('session')).toBe('session-rest-m13');
    expect(parsed.searchParams.get('workspace')).toBe('/Users/zahary/Agent Harbor');
  });

  it('encodes remote workspace and devcontainer hints safely', () => {
    const url = buildOpenIdeTaskUrl({
      taskId: 'task_123456',
      sessionId: 'session_987654',
      idePreference: 'windsurf',
      workspace: {
        mountPath: '/workspace/repo with spaces?branch=main',
        host: 'builder-01.example.com:2222',
        devcontainerDetails: {
          name: 'agent devcontainer',
          workspaceFolder: '/workspaces/agent harbor',
        },
      },
    });

    const parsed = new URL(url);
    expect(parsed.searchParams.get('ide')).toBe('windsurf');
    expect(parsed.searchParams.get('host')).toBe('builder-01.example.com:2222');
    expect(parsed.searchParams.get('workspace')).toBe('/workspace/repo with spaces?branch=main');
    expect(parsed.searchParams.get('container')).toBe('agent devcontainer');
    expect(parsed.searchParams.get('devcontainerWorkspace')).toBe('/workspaces/agent harbor');
  });

  it('asks the app for the user editor when none is chosen', () => {
    for (const idePreference of [undefined, null, '', 'ask']) {
      const parsed = new URL(buildOpenIdeTaskUrl({ taskId: 'task-rest-m13', idePreference }));
      expect(parsed.searchParams.get('ide')).toBe('ask');
    }
  });

  it('rejects unsafe task ids and normalizes invalid optional inputs', () => {
    expect(() =>
      buildOpenIdeTaskUrl({
        taskId: 'bad/id',
        idePreference: 'cursor',
      }),
    ).toThrow(OpenIdeDeepLinkError);

    const url = buildOpenIdeTaskUrl({
      taskId: 'task-rest-m13',
      sessionId: '../session',
      idePreference: 'unknown-editor',
      workspace: {
        mountPath: ' /safe/workspace ',
        host: '-V',
      },
    });

    const parsed = new URL(url);
    expect(normalizeOpenIdePreference('unknown-editor')).toBe('vscode');
    // No valid editor: the app picks the stored one or asks (AUL-AREQ3).
    expect(parsed.searchParams.get('ide')).toBe('ask');
    expect(parsed.searchParams.get('session')).toBeNull();
    expect(parsed.searchParams.get('workspace')).toBe('/safe/workspace');
    expect(parsed.searchParams.get('host')).toBeNull();
  });

  it('builds copyable remote IDE commands without local URL navigation', () => {
    const instructions = buildRemoteIdeInstructions({
      taskId: 'task-rest-m13',
      idePreference: 'cursor',
      workspace: {
        host: 'builder-01.example.com',
        mountPath: "/workspace/Agent Harbor's repo",
      },
    });

    expect(instructions.sshCommand).toBe('ssh builder-01.example.com');
    expect(instructions.ideCommand).toBe(
      `cursor --remote ssh-remote+builder-01.example.com '/workspace/Agent Harbor'"'"'s repo'`,
    );
  });
});
