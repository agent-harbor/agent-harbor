#!/usr/bin/env node
/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawn } from 'node:child_process';
import { Readable, Writable } from 'node:stream';
import fs from 'node:fs/promises';
import path from 'node:path';
import os from 'node:os';
import readline from 'node:readline/promises';
import { stdin as input, stdout as output } from 'node:process';
import { ClientSideConnection, ndJsonStream, RequestError } from '@agentclientprotocol/sdk';
import type { NewSessionRequest } from '@agentclientprotocol/sdk/dist/schema/types.gen.js';

// Minimal client handlers: we accept everything and log session updates.
function buildClientHandlers() {
  return {
    sessionUpdate: (notification: unknown) => {
      console.log('\n[event]', JSON.stringify(notification));
    },
    requestPermission: async () => ({ granted: true }),
    createTerminal: async () => ({ terminalId: 'unsupported', shell: 'sh' }),
    terminalOutput: async () => ({}),
    terminalWaitForExit: async () => ({ exitCode: 0 }),
    terminalRelease: async () => ({}),
    terminalKill: async () => ({}),
    writeTextFile: async () => ({}),
    readTextFile: async () => ({ content: '', encoding: 'utf-8' }),
  };
}

async function main() {
  const rl = readline.createInterface({ input, output });

  // Launch ah acp with default behavior (daemonize=auto). We only supply the endpoint
  // to point at the expected UDS path while keeping defaults intact.
  const logPath = await defaultLogPath();
  const externalCmd = process.env.RAW_ACP_UPSTREAM_CMD;
  const upstreamArg = process.env.RAW_ACP_UPSTREAM;
  const customCwd = process.env.RAW_ACP_CWD;

  let acp: ReturnType<typeof spawn>;
  if (externalCmd) {
    // Run a direct ACP server (e.g., "opencode acp" or "goose acp") on stdio.
    acp = spawn(externalCmd, {
      stdio: ['pipe', 'pipe', 'inherit'],
      env: { ...process.env },
      shell: true,
      cwd: customCwd || process.cwd(),
    });
  } else {
    const acpArgs = upstreamArg
      ? ['--log-file', logPath, '--log-level', 'error', 'acp', '--acp-agent-cmd', upstreamArg]
      : ['--log-file', logPath, '--log-level', 'error', 'acp'];
    const env = { ...process.env };
    acp = spawn('ah', acpArgs, { stdio: ['pipe', 'pipe', 'inherit'], env });
  }

  console.log(`[raw-acp] spawned ah pid=${acp.pid}`);

  acp.on('error', err => {
    console.error('failed to spawn ah:', err);
  });

  acp.on('exit', (code, signal) => {
    console.error(`\nah acp exited (code=${code}, signal=${signal})`);
  });

  const stream = ndJsonStream(Writable.toWeb(acp.stdin!), Readable.toWeb(acp.stdout!));
  const connection = new ClientSideConnection(() => buildClientHandlers(), stream);

  let initialized: unknown;
  try {
    console.log('[raw-acp] sending initialize');
    initialized = await withTimeout(
      connection.initialize({ protocolVersion: 1 }),
      8000,
      'initialize timed out (is an ACP agent connected to the access point?)',
    );
    console.log('[initialize]', JSON.stringify(initialized));
  } catch (err) {
    console.error('initialize failed:', err);
    acp.kill();
    rl.close();
    process.exit(1);
  }

  let running = true;

  while (running) {
    const answer = await rl
      .question(
        '\nSelect an action:\n' +
          ' 1) Start session (session/new; prints models)\n' +
          ' 2) Send custom JSON-RPC (method & params)\n' +
          ' 3) Quit\n> ',
      )
      .catch(() => '3');

    const choice = answer.trim();

    try {
      switch (choice) {
        case '1': {
          const prompt = (await rl.question('Enter session prompt: ')).trim();
          const modelId = (
            await rl.question('Optional modelId (e.g., opencode/grok-code-fast-1): ')
          ).trim();
          try {
            const req: NewSessionRequest = {
              prompt,
              cwd: process.cwd(),
              mcpServers: [],
            };
            if (modelId) {
              (req as any).modelId = modelId;
            }
            const session = await connection.newSession(req);
            console.log('[session/new]', JSON.stringify(session, null, 2));
            const models = (session as any).models?.availableModels || [];
            console.log('[models from session]', JSON.stringify(models, null, 2));
            console.log('Listening for session/update events...');
          } catch (err) {
            console.error('session/new failed:', formatError(err, 'session/new'));
          }
          break;
        }
        case '2': {
          const method = (await rl.question('Method name: ')).trim();
          const paramsRaw = await rl.question('Params JSON (or blank for {}): ');
          const params = paramsRaw.trim() ? JSON.parse(paramsRaw) : {};
          try {
            const result = await connection.extMethod(method, params);
            console.log(`[${method}]`, JSON.stringify(result, null, 2));
          } catch (err) {
            console.error(`${method} failed:`, formatError(err, method));
          }
          break;
        }
        case '3':
        case 'q':
        case 'quit':
          running = false;
          break;
        default:
          console.log('Enter 1, 2, or 3.');
      }
    } catch (err) {
      console.error('Error handling choice:', err);
    }
  }

  rl.close();
  acp.kill('SIGTERM');
}

async function withTimeout<T>(p: Promise<T>, ms: number, label: string): Promise<T> {
  return new Promise<T>((resolve, reject) => {
    const t = setTimeout(() => reject(new Error(label)), ms);
    p.then(v => {
      clearTimeout(t);
      resolve(v);
    }).catch(e => {
      clearTimeout(t);
      reject(e);
    });
  });
}

function formatError(err: unknown, label?: string) {
  if (err instanceof RequestError) {
    return `${label ?? 'request'} failed: ${err.message} (code ${err.code}) data=${JSON.stringify(
      (err as any).data ?? null,
    )}`;
  }
  if (err instanceof Error) return `${label ?? 'error'}: ${err.message}`;
  return `${label ?? 'error'}: ${JSON.stringify(err)}`;
}

async function defaultLogPath(): Promise<string> {
  const base = path.join(os.homedir(), '.local', 'share', 'agent-harbor');
  await fs.mkdir(base, { recursive: true });
  return path.join(base, 'raw-acp-client.log');
}

main().catch(err => {
  console.error('Fatal error:', err);
  process.exit(1);
});
