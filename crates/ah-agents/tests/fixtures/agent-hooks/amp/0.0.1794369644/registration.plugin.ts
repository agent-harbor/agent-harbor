/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

// Agent Harbor hook-fixture capture plugin (Amp): records every plugin event
// verbatim and rejects a tool call whose input mentions ah-deny-me.
import { appendFileSync } from 'node:fs';
const OUT = '/HOOKTMP/out/capture.jsonl';
const rec = (event: string, payload: unknown, ctx?: unknown) => {
  let c: unknown;
  try {
    c = JSON.parse(JSON.stringify(ctx ?? null));
  } catch {
    c = String(ctx);
  }
  appendFileSync(OUT, JSON.stringify({ event, payload, ctx: c }) + '\n');
};
export default function (amp: any) {
  rec('plugin.init', { keys: Object.keys(amp ?? {}) });
  for (const ev of ['agent.start', 'agent.end', 'tool.result', 'changes.prompt', 'session.start']) {
    try {
      amp.on(ev, async (e: any, ctx: any) => {
        rec(ev, e, ctx);
        return undefined;
      });
    } catch (err) {
      rec('on-failed:' + ev, String(err));
    }
  }
  amp.on('tool.call', async (e: any, ctx: any) => {
    rec('tool.call', e, ctx);
    if (JSON.stringify(e ?? {}).includes('ah-deny-me')) {
      return {
        action: 'reject',
        message: 'AH-FIXTURE-DENY: the capture plugin rejects this tool call (tool.call)',
      };
    }
    return { action: 'allow' };
  });
}
