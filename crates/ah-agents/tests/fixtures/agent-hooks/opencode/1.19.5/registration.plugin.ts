/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Agent Harbor hook-fixture capture plugin: records every plugin hook's
// arguments verbatim and blocks a tool call whose args mention ah-deny-me.
import { appendFileSync } from 'node:fs';
const OUT = '/HOOKTMP/out/capture.jsonl';
const rec = (hook: string, input: unknown, output?: unknown) => {
  appendFileSync(OUT, JSON.stringify({ hook, input, output }) + '\n');
};
export const AhCapture = async (ctx: any) => {
  rec('plugin.init', {
    directory: ctx?.directory,
    worktree: ctx?.worktree,
    keys: Object.keys(ctx ?? {}),
  });
  return {
    event: async (input: any) => {
      rec('event', input);
    },
    'chat.message': async (input: any, output: any) => {
      rec('chat.message', input, output);
    },
    'permission.ask': async (input: any, output: any) => {
      rec('permission.ask', input, output);
    },
    'command.execute.before': async (input: any, output: any) => {
      rec('command.execute.before', input, output);
    },
    'tool.execute.before': async (input: any, output: any) => {
      rec('tool.execute.before', input, output);
      if (JSON.stringify(output ?? {}).includes('ah-deny-me')) {
        throw new Error(
          'AH-FIXTURE-DENY: the capture hook blocks this tool call (tool.execute.before)',
        );
      }
    },
    'tool.execute.after': async (input: any, output: any) => {
      rec('tool.execute.after', input, output);
    },
    'shell.env': async (input: any, output: any) => {
      rec('shell.env', input, output);
    },
  };
};
