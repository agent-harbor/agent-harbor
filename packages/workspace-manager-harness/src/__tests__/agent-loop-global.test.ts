/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The manager harness runs the model's snippets with the harness bound to
 * `m`, the global its system prompt programs against. It used to bind the
 * coding harness's `h`, so every snippet a model wrote by the prompt failed
 * with "m is not defined" before it could create a session.
 */

import { describe, it, expect } from 'vitest';
import * as os from 'node:os';
import { runManagerAgentLoop } from '../agent-loop.js';
import { buildSystemPrompt } from '../system-prompt.js';
import type { SessionConfig, SessionInfo } from '../harness-types.js';

describe('runManagerAgentLoop', () => {
  it('runs a snippet written against the prompt global `m`', async () => {
    const prompt = buildSystemPrompt({ task: 'x', workspaceRoot: os.tmpdir() });
    expect(prompt).toContain('m.createSession');

    const created: SessionConfig[] = [];
    const createSession = async (config: SessionConfig): Promise<SessionInfo> => {
      created.push(config);
      return { id: 'sub-1', status: 'queued', prompt: config.prompt, role: config.role };
    };
    const snippet = [
      "const session = await m.createSession({ prompt: 'spawned by the manager', role: 'implementation' });",
      "console.log('spawned ' + session.id);",
      "m.done({ status: 'solved', summary: 'spawned ' + session.id });",
    ].join('\n');

    const result = await runManagerAgentLoop({
      task: 'spawn one sub-session',
      workspaceRoot: os.tmpdir(),
      maxTurns: 1,
      sendToLlm: async () => snippet,
      createSession,
    });

    expect(created).toEqual([{ prompt: 'spawned by the manager', role: 'implementation' }]);
    expect(result.finalResult).toMatchObject({ status: 'solved', summary: 'spawned sub-1' });
  });
});
