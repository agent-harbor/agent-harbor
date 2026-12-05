/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The call engine for the WebUI's call tests: the voice prototypes' conductor
 * (`PoC/voice-mode/conductor/call_server.py --engine`), started through the
 * same launcher as the hub's own bridge test
 * (`crates/ah-rest-server/tests/support/conductor_engine.py`): its default
 * cascade talker on the conductor's local stubs (no GPU, no network), and a
 * test token from a credentials directory this file makes. The hub is pointed
 * at it with `AH_VOICE_ENGINE_URL` and `AH_VOICE_ENGINE_TOKEN`.
 *
 * It needs the conductor's Python environment: `PoC/voice-mode/conductor/
 * run.sh` makes it once under `~/.cache/agent-harbor/voice-poc/conductor/venv`,
 * or `AH_VOICE_CONDUCTOR_PYTHON` names another.
 */

import { spawn } from 'node:child_process';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';

import { Proc, REPO_ROOT, TestLog, ensure, waitFor } from '../shf-m14/fleet-harness';

/** A token for a hub and engine that live only for one test. */
export const ENGINE_TOKEN = 'webui-calls-test-token';

export interface Conductor {
  /** `ws://127.0.0.1:<port>/engine`, for `AH_VOICE_ENGINE_URL`. */
  engineUrl: string;
  proc: Proc;
}

export async function startConductor(root: string, log: TestLog): Promise<Conductor> {
  const conductorDir = path.join(REPO_ROOT, 'PoC', 'voice-mode', 'conductor');
  const python =
    process.env.AH_VOICE_CONDUCTOR_PYTHON ??
    path.join(os.homedir(), '.cache/agent-harbor/voice-poc/conductor/venv/bin/python');
  ensure(
    fs.existsSync(python),
    `the conductor's Python is at ${python} (run PoC/voice-mode/conductor/run.sh once, or set AH_VOICE_CONDUCTOR_PYTHON)`,
    log,
  );
  const credentials = path.join(root, 'engine-credentials');
  fs.mkdirSync(credentials, { recursive: true });
  fs.writeFileSync(path.join(credentials, 'call-engine-token'), ENGINE_TOKEN, { mode: 0o600 });
  const portFile = path.join(root, 'engine-port');
  // The dev shell's PYTHONPATH holds packages for another Python; the
  // conductor's own environment must not see them.
  const env = { ...process.env };
  delete env.PYTHONPATH;
  delete env.PYTHONHOME;
  const output = fs.openSync(path.join(log.dir, `conductor-${path.basename(root)}.log`), 'a');
  const child = spawn(
    python,
    [
      path.join(REPO_ROOT, 'crates/ah-rest-server/tests/support/conductor_engine.py'),
      conductorDir,
      portFile,
      credentials,
    ],
    { cwd: conductorDir, env, stdio: ['pipe', output, output] },
  );
  const proc = new Proc('conductor', child);
  const port = await waitFor('the call engine to answer', 120_000, log, async () => {
    ensure(proc.running, 'the conductor launcher is still running', log);
    const text = fs.existsSync(portFile) ? fs.readFileSync(portFile, 'utf8').trim() : '';
    return text ? Number(text) : undefined;
  });
  log.record(`call engine on port ${port}`);
  return { engineUrl: `ws://127.0.0.1:${port}/engine`, proc };
}
