/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

/**
 * Real `ah` processes for the Self-Hosted-Fleet M14 and M15 browser tests
 * (`shf-m15/` imports this file).
 *
 * The same shapes as the Rust harnesses (`crates/ah-cli/tests/common/
 * oss_hub_harness.rs`, `workstation_harness.rs`), driven from the spec so the
 * browser can be pointed at them:
 *
 * - {@link startHub}: a single-user `ah server start` hub — REST and fleet
 *   QUIC, `AH_API_KEY` authenticated, BYO executors enabled, file-backed
 *   SQLite.
 * - {@link enrollExecutor}: an `ah server enrollment-agent` enrolled through
 *   `ah login --bootstrap-token-file` with a token minted by the
 *   operator route; its stand-in agent records where it ran.
 * - {@link startWorkstation}: an `ah daemon serve` whose `[servers.hub]`
 *   catalog entry reaches the hub with its API key in an `api_key_file`, and
 *   which serves the CSR WebUI (`AH_WEBUI_DIR`); {@link Workstation.loginUrl}
 *   is `ah webui --login-url`.
 *
 * Every process writes into the test's log directory
 * (`target/test-logs/webui-e2e/<suite>/`); a failure names the log and its
 * size. Only processes this harness started are ever signalled, by PID.
 */

import { type ChildProcess, execFile, spawn } from 'node:child_process';
import { randomUUID } from 'node:crypto';
import * as fs from 'node:fs';
import * as net from 'node:net';
import * as dgram from 'node:dgram';
import * as os from 'node:os';
import * as path from 'node:path';
import { promisify } from 'node:util';

const execFileAsync = promisify(execFile);

/** The repository root (this file is `webui/e2e-tests/shf-m14/…`). */
export const REPO_ROOT = path.resolve(__dirname, '..', '..', '..');

/** The `ah` binary under test (`AH_BIN`, else the debug build). */
export function ahBin(): string {
  if (process.env.AH_BIN) return process.env.AH_BIN;
  const target = process.env.CARGO_TARGET_DIR ?? path.join(REPO_ROOT, 'target');
  return path.join(target, 'debug', 'ah');
}

/** The CSR WebUI build the daemon serves (`AH_WEBUI_DIR`). */
export function webuiDir(): string {
  return process.env.AH_WEBUI_DIR ?? path.join(REPO_ROOT, 'webui', 'app', 'dist', 'client');
}

/** One log per test, with one sibling log per process. */
export class TestLog {
  readonly dir: string;
  readonly path: string;

  constructor(testName: string, suite = 'shf-m14') {
    this.dir = path.join(REPO_ROOT, 'target', 'test-logs', 'webui-e2e', suite);
    fs.mkdirSync(this.dir, { recursive: true });
    this.path = path.join(this.dir, `${testName}-${randomUUID()}.log`);
    fs.writeFileSync(this.path, `test=${testName}\n`);
  }

  record(line: string): void {
    fs.appendFileSync(this.path, `${line}\n`);
  }

  /** A sibling log file for one process, recorded in the test log. */
  processLog(label: string): string {
    const file = this.path.replace(/\.log$/, `-${label}.log`);
    this.record(`process log ${label}: ${file}`);
    return file;
  }

  /** The log's path and size, for a failure message. */
  context(): string {
    const size = fs.existsSync(this.path) ? fs.statSync(this.path).size : 0;
    return `log=${this.path} (${size} bytes)`;
  }
}

/** Fail with the log named. */
export function ensure(condition: unknown, message: string, log: TestLog): asserts condition {
  if (!condition) {
    throw new Error(`${message}; ${log.context()}`);
  }
}

const sleep = (ms: number) => new Promise(resolve => setTimeout(resolve, ms));

/** Poll `probe` until it answers non-undefined, or fail after `timeoutMs`. */
export async function waitFor<T>(
  what: string,
  timeoutMs: number,
  log: TestLog,
  probe: () => Promise<T | undefined>,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  let lastError: unknown;
  for (;;) {
    try {
      const value = await probe();
      if (value !== undefined) return value;
    } catch (error) {
      lastError = error;
    }
    if (Date.now() > deadline) {
      throw new Error(
        `timed out waiting for ${what}${lastError ? ` (last error: ${String(lastError)})` : ''}; ${log.context()}`,
      );
    }
    await sleep(250);
  }
}

async function freeTcpPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = net.createServer();
    server.once('error', reject);
    server.listen(0, '127.0.0.1', () => {
      const address = server.address();
      const port = typeof address === 'object' && address ? address.port : 0;
      server.close(() => resolve(port));
    });
  });
}

async function freeUdpPort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const socket = dgram.createSocket('udp4');
    socket.once('error', reject);
    socket.bind(0, '127.0.0.1', () => {
      const port = socket.address().port;
      socket.close(() => resolve(port));
    });
  });
}

/** The environment of a hermetic `ah` process: no inherited server or credential. */
function hermeticEnv(extra: Record<string, string>): NodeJS.ProcessEnv {
  const removed = new Set([
    'AH_API_BASE_URL',
    'AH_API_KEY',
    'AH_API_KEY_FILE',
    'AH_API_KEYS_DIR',
    'AH_REMOTE_SERVER',
    'AH_REST_BASE_URL',
    'AH_SERVERS_CONFIG',
    'AH_DAEMON_PID_FILE',
    'AH_DAEMON_CONTROL_SOCK',
    'AH_REST_TOKEN',
    'AH_REST_BEARER',
    'AH_JWT_SECRET',
    'AH_EXECUTOR_BOOTSTRAP_TOKEN',
    'AH_PLATFORM_BOT_TOKEN',
    'AH_PLATFORM_BOT_TOKEN_FILE',
    'XDG_CONFIG_HOME',
    'TMUX',
    'TMUX_PANE',
  ]);
  // Run from inside an agent session (an agent testing its own change), the
  // environment also names that session and its agent: its id and sockets,
  // and the agent binaries `ah <agent>` launches. A test process that kept
  // them would attach what it starts to the outer session and launch the
  // real agent rather than the test's stand-in.
  const inheritedSession =
    /^(AH_SESSION_|AH_RECORDER_|AH_CMDTRACE_|AH_NOTIFICATION_|AH_MONITORING|AH_AGENT_LAUNCHED_BY$|AH_[A-Z_]+_BINARY$|CLAUDE_CODE_|CLAUDECODE$)/;
  const env: NodeJS.ProcessEnv = Object.fromEntries(
    Object.entries(process.env).filter(([key]) => !removed.has(key) && !inheritedSession.test(key)),
  );
  return { ...env, RUST_LOG: 'info', ...extra };
}

/** A process this harness started; stopped (by its PID only) on {@link stop}. */
export class Proc {
  constructor(
    readonly label: string,
    readonly child: ChildProcess,
  ) {}

  get running(): boolean {
    return this.child.exitCode === null && this.child.signalCode === null;
  }

  async stop(): Promise<void> {
    if (!this.running) return;
    this.child.kill('SIGTERM');
    const deadline = Date.now() + 20_000;
    while (this.running && Date.now() < deadline) {
      await sleep(100);
    }
    if (this.running) this.child.kill('SIGKILL');
  }
}

function spawnAh(
  label: string,
  args: string[],
  env: Record<string, string>,
  log: TestLog,
  cwd?: string,
): Proc {
  const output = fs.openSync(log.processLog(`${label}-stdio`), 'a');
  log.record(`spawn ${label}: ah ${args.join(' ')}`);
  const child = spawn(ahBin(), args, {
    env: hermeticEnv({ AH_LOG_FILE: log.processLog(label), ...env }),
    stdio: ['ignore', output, output],
    ...(cwd ? { cwd } : {}),
  });
  return new Proc(label, child);
}

/** Run `ah <args>` to completion; fails on a non-zero exit. */
export async function runAh(
  label: string,
  args: string[],
  env: Record<string, string>,
  log: TestLog,
): Promise<string> {
  try {
    const { stdout, stderr } = await execFileAsync(ahBin(), args, {
      env: hermeticEnv({ AH_LOG_FILE: log.processLog(label), ...env }),
      maxBuffer: 16 * 1024 * 1024,
    });
    log.record(`ah ${args.join(' ')}: ok stdout=${stdout} stderr=${stderr}`);
    return stdout;
  } catch (error) {
    const failure = error as { stdout?: string; stderr?: string; message: string };
    log.record(
      `ah ${args.join(' ')}: FAILED ${failure.message} stdout=${failure.stdout} stderr=${failure.stderr}`,
    );
    throw new Error(`ah ${args[0]} ${args[1] ?? ''} failed: ${failure.stderr}; ${log.context()}`);
  }
}

/** A fresh, short temporary root (Unix socket paths are at most 108 bytes). */
export function tempRoot(prefix: string): string {
  return fs.mkdtempSync(path.join('/tmp', `${prefix}-`));
}

// =============================================================================
// The hub
// =============================================================================

export interface Hub {
  restBase: string;
  fleetUrl: string;
  apiKey: string;
  home: string;
  proc: Proc;
  /** `GET` an authenticated hub path and decode its JSON body. */
  getJson: (pathname: string) => Promise<any>;
}

/**
 * Start a hub of the test's own. `extraEnv` adds to the hub's environment
 * (for example `AH_NOTIFICATION_VAPID_PRIVATE_KEY`, which the hermetic
 * environment otherwise strips with every inherited `AH_NOTIFICATION_*`).
 */
export async function startHub(
  root: string,
  log: TestLog,
  extraEnv: Record<string, string> = {},
): Promise<Hub> {
  const home = path.join(root, 'hub-home');
  fs.mkdirSync(path.join(home, 'sockets'), { recursive: true });
  const restPort = await freeTcpPort();
  const fleetPort = await freeUdpPort();
  // Benchmarks that probe the hub from another machine need a reachable listener.
  const restHost = process.env.AH_BENCH_REST_HOST ?? '127.0.0.1';
  const apiKey = `sk-m14-${randomUUID().replace(/-/g, '')}`;
  const pidFile = path.join(home, 'daemon.pid');
  const restBase = `http://127.0.0.1:${restPort}`;
  const fleetUrl = `https://127.0.0.1:${fleetPort}`;
  const proc = spawnAh(
    'hub',
    [
      'server',
      'start',
      '--rest-host',
      restHost,
      '--rest-port',
      String(restPort),
      '--fleet-listen',
      `127.0.0.1:${fleetPort}`,
      '--db-path',
      path.join(home, 'daemon.sqlite'),
      '--acp-standard-agents=false',
      '--acp-agent-cmd',
      '/bin/echo',
      '--acp-uds',
      path.join(home, 'acp.sock'),
    ],
    {
      AH_HOME: home,
      HOME: home,
      AH_DAEMON_PID_FILE: pidFile,
      AH_DAEMON_CONTROL_SOCK: path.join(home, 'daemon.sock'),
      AH_DAEMON_DB_PATH: path.join(home, 'daemon.sqlite'),
      AH_SOCKET_DIR: path.join(home, 'sockets'),
      AH_API_KEY: apiKey,
      AH_BYO_EXECUTOR_ENABLED: '1',
      AH_EXECUTOR_GATEWAY_URL: fleetUrl,
      AH_PREWARM_ENABLED: 'false',
      ...extraEnv,
    },
    log,
  );
  await waitFor('the hub to listen', 240_000, log, async () => {
    ensure(proc.running, 'ah server start exited early', log);
    const pid = fs.existsSync(pidFile) ? JSON.parse(fs.readFileSync(pidFile, 'utf8')) : undefined;
    if (!pid?.rest || !pid?.fleet) return undefined;
    const health = await fetch(`${restBase}/api/v1/healthz`);
    return health.ok ? true : undefined;
  });
  const getJson = async (pathname: string) => {
    const response = await fetch(`${restBase}${pathname}`, {
      headers: { Authorization: `ApiKey ${apiKey}` },
    });
    const body = await response.text();
    if (!response.ok) throw new Error(`GET ${pathname} answered ${response.status}: ${body}`);
    return JSON.parse(body);
  };
  log.record(`hub ready at ${restBase} (fleet ${fleetUrl})`);
  return { restBase, fleetUrl, apiKey, home, proc, getJson };
}

// =============================================================================
// Executors
// =============================================================================

export interface Executor {
  executorId: string;
  /** Where its stand-in agent records each run: `<display id>\t<pwd -P>`. */
  marker: string;
  /** Where its sessions' recorders bind their sockets (`<session id>.sock`). */
  socketDir: string;
  proc: Proc;
}

/** How an executor's stand-in agent behaves. */
export interface ExecutorOptions {
  /**
   * Shell run by the stand-in after it records its run (default `exit 0`):
   * e.g. a program that reads its terminal and answers.
   */
  agentBody?: string;
}

/** The runs an executor's stand-in recorded. */
export function runs(executor: Executor): string[] {
  return fs.existsSync(executor.marker)
    ? fs.readFileSync(executor.marker, 'utf8').split('\n').filter(Boolean)
    : [];
}

export async function enrollExecutor(
  hub: Hub,
  root: string,
  displayId: string,
  log: TestLog,
  options: ExecutorOptions = {},
): Promise<Executor> {
  const base = path.join(root, displayId);
  const home = path.join(base, 'home');
  const stateDir = path.join(base, 'enrollment-daemon');
  const controlSock = path.join(base, 'enroll.sock');
  fs.mkdirSync(home, { recursive: true });
  fs.mkdirSync(stateDir, { recursive: true });

  const minted = await fetch(`${hub.restBase}/api/v1/executors/bootstrap-token`, {
    method: 'POST',
    headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({ executor_id: displayId, expires_in_seconds: 900 }),
  });
  ensure(minted.ok, `minting a bootstrap token answered ${minted.status}`, log);
  const { bootstrap_token: token, executor_id: executorId } = (await minted.json()) as {
    bootstrap_token: string;
    executor_id: string;
  };
  const tokenFile = path.join(root, `${displayId}.token`);
  fs.writeFileSync(tokenFile, `${token}\n`, { mode: 0o600 });
  await runAh(
    `enroll-${displayId}`,
    [
      'login',
      '--state-dir',
      stateDir,
      '--control-socket',
      controlSock,
      '--server',
      hub.restBase,
      '--fleet-url',
      hub.fleetUrl,
      '--enrollment',
      'hub',
      '--identity-provider',
      'spiffe',
      '--default',
      '--unless-enrolled',
      '--bootstrap-token-file',
      tokenFile,
    ],
    { AH_HOME: home, HOME: home },
    log,
  );

  // The stand-in agent: answers a launcher's version probe, records the
  // executor and directory it ran in, then runs the test's body.
  const binDir = path.join(base, 'bin');
  fs.mkdirSync(binDir, { recursive: true });
  const marker = path.join(root, `${displayId}.ran`);
  fs.writeFileSync(
    path.join(binDir, 'claude'),
    `#!/bin/sh\ncase "$1" in --version) echo '1.0.0 (Claude Code)'; exit 0;; esac\n` +
      `printf '%s\\t%s\\n' '${displayId}' "$(pwd -P)" >> '${marker}'\n` +
      `${options.agentBody ?? 'exit 0'}\n`,
    { mode: 0o755 },
  );
  // Short and private: a Unix socket path is at most 108 bytes.
  const socketDir = path.join(base, 'sock');
  fs.mkdirSync(socketDir, { recursive: true, mode: 0o700 });
  const proc = spawnAh(
    `enrollment-agent-${displayId}`,
    [
      'server',
      'enrollment-agent',
      '--state-dir',
      stateDir,
      '--control-socket',
      controlSock,
      '--dev-mode-allow-missing-groups',
      '--idle-shutdown',
      'never',
      '--pid-file',
      path.join(base, 'enroll.pid'),
    ],
    {
      AH_HOME: home,
      HOME: home,
      PATH: `${binDir}:${process.env.PATH ?? ''}`,
      AH_EXECUTOR_FEATURES_MANIFEST: path.join(root, `${displayId}.features.yaml`),
      AH_EXECUTOR_WORKSPACE_ROOTS: root,
      AH_SCRATCH_WORKSPACES_DIR: path.join(base, 'scratch'),
      AH_SOCKET_DIR: socketDir,
    },
    log,
  );
  // Connected, as the hub itself reports it: its inventory lists the executor.
  await waitFor(`executor ${executorId} to connect`, 240_000, log, async () => {
    ensure(proc.running, `the enrollment daemon of ${displayId} exited`, log);
    const listing = await hub.getJson('/api/v1/executors');
    return (listing.items as Array<{ id: string }>).some(item => item.id === executorId)
      ? true
      : undefined;
  });
  log.record(`executor ${executorId} connected`);
  return { executorId, marker, socketDir, proc };
}

// =============================================================================
// The workstation
// =============================================================================

export interface Workstation {
  restUrl: string;
  proc: Proc;
  /** A one-time sign-in link to the daemon's WebUI (`ah webui --login-url`). */
  loginUrl: () => Promise<string>;
  /**
   * The environment the daemon runs in (its own AH_HOME, sockets, catalog):
   * an `ah` command run with it reaches this daemon, as a command a user runs
   * on that machine reaches theirs.
   */
  env: Record<string, string>;
}

/**
 * Start a workstation daemon serving the CSR WebUI. With `hub`, its catalog
 * names the hub (`[servers.hub]`, API key in an `api_key_file`) and it waits
 * until the hub is online. `extraEnv` is added to the daemon's environment
 * (e.g. a `PATH` with a stand-in agent for the sessions it launches itself).
 */
export async function startWorkstation(
  root: string,
  hub: Hub | undefined,
  log: TestLog,
  extraEnv: Record<string, string> = {},
): Promise<Workstation> {
  const base = path.join(root, 'workstation');
  const ahHome = path.join(base, 'ah-home');
  const runtime = path.join(base, 'runtime');
  const xdgConfig = path.join(base, 'xdg-config');
  for (const dir of [ahHome, runtime, xdgConfig]) {
    fs.mkdirSync(dir, { recursive: true, mode: 0o700 });
  }
  const catalog = path.join(base, 'servers.toml');
  if (hub) {
    const keyFile = path.join(base, 'hub.apikey');
    fs.writeFileSync(keyFile, `${hub.apiKey}\n`, { mode: 0o600 });
    fs.writeFileSync(
      catalog,
      `[servers.hub]\nurl = "${hub.restBase}"\nauth_mode = "api_key"\napi_key_file = "${keyFile}"\nenabled = true\n`,
    );
  } else {
    fs.writeFileSync(catalog, '');
  }
  const pidFile = path.join(base, 'daemon.pid');
  const controlSock = path.join(base, 'daemon.sock');
  const env: Record<string, string> = {
    HOME: base,
    AH_HOME: ahHome,
    AH_SERVERS_CONFIG: catalog,
    AH_DAEMON_DB_PATH: path.join(base, 'daemon.db'),
    AH_DAEMON_PID_FILE: pidFile,
    AH_DAEMON_CONTROL_SOCK: controlSock,
    XDG_RUNTIME_DIR: runtime,
    XDG_CONFIG_HOME: xdgConfig,
    AH_WEBUI_DIR: webuiDir(),
    ...extraEnv,
  };
  const proc = spawnAh(
    'workstation-daemon',
    [
      'daemon',
      'serve',
      '--idle-timeout',
      '3600',
      '--pid-file',
      pidFile,
      '--control-sock',
      controlSock,
      '--rest-port',
      '0',
      '--no-acp',
      '--task-manager-sock',
      path.join(base, 'tm.sock'),
      '--recordings-dir',
      path.join(base, 'recordings'),
    ],
    env,
    log,
  );
  const restUrl = await waitFor('the workstation daemon to listen', 240_000, log, async () => {
    ensure(proc.running, 'the workstation daemon exited early', log);
    if (!fs.existsSync(pidFile)) return undefined;
    const pid = JSON.parse(fs.readFileSync(pidFile, 'utf8')) as {
      rest?: { host: string; port: number };
    };
    if (!pid.rest) return undefined;
    const url = `http://${pid.rest.host}:${pid.rest.port}`;
    const health = await fetch(`${url}/api/v1/healthz`);
    return health.ok ? url : undefined;
  });
  if (hub) {
    await waitFor('the workstation to reach the hub', 240_000, log, async () => {
      const response = await fetch(`${restUrl}/api/v1/fleet/servers`);
      if (!response.ok) return undefined;
      const { servers } = (await response.json()) as {
        servers: Array<{ name: string; state: string }>;
      };
      return servers.some(server => server.name === 'hub' && server.state === 'online')
        ? true
        : undefined;
    });
  }
  log.record(`workstation ready at ${restUrl}`);
  const loginUrl = async () => {
    const out = await runAh('webui-login-url', ['webui', '--login-url'], env, log);
    const url = out.trim().split('\n').pop() ?? '';
    ensure(url.includes('/api/v1/auth/ui-login'), `ah webui printed no login link`, log);
    // The link is single-use and is never logged.
    return url;
  };
  return { restUrl, proc, loginUrl, env };
}

/** Remove a temporary root (best effort). */
export function removeRoot(root: string): void {
  if (root.startsWith(os.tmpdir()) || root.startsWith('/tmp/')) {
    fs.rmSync(root, { recursive: true, force: true });
  }
}
