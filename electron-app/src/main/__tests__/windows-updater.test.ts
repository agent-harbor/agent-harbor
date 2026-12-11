/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The Windows app's update UI (BPP-M2u; specs/Packaging.md § "Windows
 * Updates"; PKG-AREQ8 item 13 for the live-session test).
 *
 * Test doubles, and why each is needed:
 * - The update helper (`ah-update-helper.exe`) is a Windows program that
 *   downloads a signed MSI and runs `msiexec`; it cannot run here, and its
 *   own behaviour is tested in `crates/ah-windows-updater`. The helper runs
 *   are therefore scripted stdout in exactly the JSON shapes of its contract,
 *   and `apply` is a scripted line source. The parsers are tested on the
 *   same shapes, so a contract drift fails here.
 * - The daemon's session list is scripted for the same reason: the real one
 *   needs a running per-user daemon with sessions in each state. The
 *   functions that read `ah daemon status --json` and
 *   `ah --json session list --all` output are tested on that real output's
 *   shape.
 * - Timers are recorded and fired by hand, because the real intervals are a
 *   minute, two minutes and six hours.
 * - Quitting the app and the Background Process, notifications and the
 *   confirmation dialog are recorders: the real ones end this test process or
 *   need a desktop session.
 * The stale-directory cleanup runs against real directories, files and
 *   symlinks in a temporary directory; only "the helper is running" (Windows
 *   refusing to delete a running image) is simulated, by one `removeFile`
 *   that fails with `EBUSY` as Windows does.
 */

import { test, expect } from '@playwright/test';
import {
  lstat,
  mkdir,
  mkdtemp,
  readdir,
  readFile,
  rm,
  stat,
  symlink,
  writeFile,
} from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import {
  APPLY_STATUS,
  CHECK_INTERVAL_MS,
  FIRST_CHECK_DELAY_MS,
  LAST_RESULT_SETTLE_MS,
  LIVE_SESSION_STATUSES,
  SESSIONS_POLL_INTERVAL_MS,
  UPDATES_DISABLED_LABEL,
  WindowsUpdater,
  countLiveSessions,
  parseApplyEvent,
  parseCheckOutput,
  parseDaemonStatus,
  parseLastResult,
  parseStageOutput,
  removeStaleHelperDirectories,
  reportLastResult,
  type HelperRun,
  type InstallConfirmation,
  type SessionsReport,
  type UpdaterNotice,
  type UpdatesFs,
} from '../windows-updater';

const quiet = { log: () => undefined, warn: () => undefined, error: () => undefined };

/** Let pending promise chains run. */
async function settle(): Promise<void> {
  for (let i = 0; i < 20; i++) await new Promise(resolve => setImmediate(resolve));
}

const AVAILABLE = JSON.stringify({
  status: 'available',
  installed: '1.0.0',
  version: '1.2.3',
  scope: 'user',
  installDir: 'C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor',
});

interface Timer {
  callback: () => void;
  ms: number;
  cleared: boolean;
}

/** A scripted helper, daemon and apply process around one updater. */
function harness(
  options: {
    check?: string[];
    stage?: string;
    sessions?: Array<SessionsReport | Error>;
    confirm?: boolean;
    stopIdleDaemon?: boolean;
  } = {},
) {
  const timers: Timer[] = [];
  const helperCalls: string[][] = [];
  const notices: UpdaterNotice[] = [];
  const confirmations: InstallConfirmation[] = [];
  const events: string[] = [];
  const applyStarts: Array<{ helper: string; args: string[]; cwd: string }> = [];
  let lineListener: ((line: string) => void) | null = null;
  let exitListener: ((code: number | null) => void) | null = null;
  let checkIndex = 0;
  let sessionsIndex = 0;
  const checks = options.check ?? [AVAILABLE];
  const sessions = options.sessions ?? [{ daemonRunning: false, live: 0 }];
  let changes = 0;

  const updater = new WindowsUpdater({
    guiPid: 4242,
    runHelper: async (args): Promise<HelperRun> => {
      helperCalls.push(args);
      if (args[0] === 'check') {
        const stdout = checks[Math.min(checkIndex++, checks.length - 1)] ?? '';
        return { exitCode: 0, stdout, stderr: '' };
      }
      if (args[0] === 'stage') {
        const stdout =
          options.stage ??
          JSON.stringify({
            status: 'staged',
            helper:
              'C:\\L\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef\\ah-update-helper.exe',
            dir: 'C:\\L\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef',
          });
        return { exitCode: 0, stdout, stderr: '' };
      }
      throw new Error(`unexpected helper call ${args.join(' ')}`);
    },
    startApply: (helper, args, cwd) => {
      applyStarts.push({ helper, args, cwd });
      return {
        onLine: listener => (lineListener = listener),
        onExit: listener => (exitListener = listener),
      };
    },
    querySessions: async () => {
      events.push('querySessions');
      const next = sessions[Math.min(sessionsIndex++, sessions.length - 1)];
      if (next instanceof Error) throw next;
      return next ?? { daemonRunning: false, live: 0 };
    },
    quitBackgroundProcess: async () => void events.push('quitBackgroundProcess'),
    stopIdleDaemon: options.stopIdleDaemon
      ? async () => void events.push('stopIdleDaemon')
      : undefined,
    quitApp: () => void events.push('quitApp'),
    notify: notice => void notices.push(notice),
    confirm: async question => {
      confirmations.push(question);
      return options.confirm ?? true;
    },
    forgetLastResult: async () => void events.push('forgetLastResult'),
    onChange: () => void changes++,
    setTimer: (callback, ms) => {
      const timer = { callback, ms, cleared: false };
      timers.push(timer);
      return timer;
    },
    clearTimer: handle => void ((handle as Timer).cleared = true),
    logger: quiet,
  });

  /** Fire the newest live timer with this delay. */
  async function fire(ms: number): Promise<void> {
    const timer = [...timers].reverse().find(t => t.ms === ms && !t.cleared);
    if (!timer) throw new Error(`no pending timer of ${ms} ms`);
    timer.cleared = true;
    timer.callback();
    await settle();
  }

  async function emit(line: Record<string, unknown>): Promise<void> {
    if (!lineListener) throw new Error('apply has not started');
    lineListener(JSON.stringify(line));
    await settle();
  }

  return {
    updater,
    timers,
    helperCalls,
    notices,
    confirmations,
    events,
    applyStarts,
    fire,
    emit,
    exit: async (code: number | null) => {
      exitListener?.(code);
      await settle();
    },
    pending: (ms: number) => timers.filter(t => t.ms === ms && !t.cleared).length,
    changes: () => changes,
  };
}

test.describe('windows updater: helper contract parsers', () => {
  test('check results', () => {
    expect(parseCheckOutput('{"status":"disabled","source":"machine"}\n')).toEqual({
      status: 'disabled',
      source: 'machine',
    });
    expect(parseCheckOutput('{"status":"not-installed"}')).toEqual({ status: 'not-installed' });
    expect(parseCheckOutput('{"status":"up-to-date","installed":"1.0.0"}')).toEqual({
      status: 'up-to-date',
      installed: '1.0.0',
    });
    expect(parseCheckOutput(`noise\n${AVAILABLE}\n`)).toEqual({
      status: 'available',
      installed: '1.0.0',
      version: '1.2.3',
      scope: 'user',
      installDir: 'C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor',
    });
    expect(parseCheckOutput('{"status":"error","reason":"offline"}')).toEqual({
      status: 'error',
      reason: 'offline',
    });
    // Outside the contract: always an error, never an offer.
    expect(parseCheckOutput('').status).toBe('error');
    expect(
      parseCheckOutput(
        '{"status":"available","version":"2.0.0","scope":"everyone","installDir":"C:\\\\x"}',
      ).status,
    ).toBe('error');
    expect(parseCheckOutput('{"status":"surprise"}').status).toBe('error');
  });

  test('stage results', () => {
    expect(parseStageOutput('{"status":"staged","helper":"C:\\\\h.exe","dir":"C:\\\\d"}')).toEqual({
      status: 'staged',
      helper: 'C:\\h.exe',
      dir: 'C:\\d',
    });
    expect(parseStageOutput('{"status":"error","reason":"disk full"}')).toEqual({
      status: 'error',
      reason: 'disk full',
    });
    expect(parseStageOutput('{"status":"staged"}').status).toBe('error');
    expect(parseStageOutput('garbage').status).toBe('error');
  });

  test('apply events', () => {
    expect(parseApplyEvent('{"event":"checking"}')).toEqual({ event: 'checking' });
    expect(parseApplyEvent('{"event":"downloading","received":5,"total":10}')).toEqual({
      event: 'downloading',
      received: 5,
      total: 10,
    });
    expect(parseApplyEvent('{"event":"verified","version":"1.2.3"}')).toEqual({
      event: 'verified',
      version: '1.2.3',
    });
    expect(parseApplyEvent('{"event":"waiting"}')).toEqual({ event: 'waiting' });
    expect(parseApplyEvent('{"event":"installing","scope":"machine"}')).toEqual({
      event: 'installing',
      scope: 'machine',
    });
    expect(
      parseApplyEvent(
        '{"event":"finished","status":13,"msiexecExitCode":1603,"reason":"msiexec failed"}',
      ),
    ).toEqual({ event: 'finished', status: 13, msiexecExitCode: 1603, reason: 'msiexec failed' });
    expect(parseApplyEvent('{"event":"finished","status":0,"msiexecExitCode":null}')).toEqual({
      event: 'finished',
      status: 0,
      msiexecExitCode: null,
      reason: null,
    });
    expect(parseApplyEvent('{"event":"finished"}')).toBeNull();
    expect(parseApplyEvent('not json')).toBeNull();
    expect(parseApplyEvent('{"event":"unknown"}')).toBeNull();
  });

  test('last-result.json', () => {
    const text = JSON.stringify({
      version: '1.2.3',
      status: 13,
      msiexecExitCode: 1603,
      restartRequired: false,
      log: 'C:\\x\\msiexec.log',
      reason: 'msiexec failed',
      finishedAt: '2026-11-26T10:00:00Z',
    });
    expect(parseLastResult(text)).toEqual({
      version: '1.2.3',
      status: 13,
      msiexecExitCode: 1603,
      restartRequired: false,
      log: 'C:\\x\\msiexec.log',
      reason: 'msiexec failed',
      finishedAt: '2026-11-26T10:00:00Z',
    });
    expect(parseLastResult('{"version":"1.2.3"}')).toBeNull();
    expect(parseLastResult('[]')).toBeNull();
  });
});

test.describe('windows updater: the live-session test (PKG-AREQ8 item 13)', () => {
  test('daemon status', () => {
    // `ah daemon status --json` pretty-prints one object.
    expect(parseDaemonStatus('{\n  "status": "running",\n  "pid": 12\n}\n')).toBe(true);
    expect(parseDaemonStatus('{\n  "status": "not-running",\n  "reason": "no PID file"\n}\n')).toBe(
      false,
    );
    expect(() => parseDaemonStatus('')).toThrow();
  });

  test('exactly queued, provisioning, running, pausing, resuming and stopping are live', () => {
    expect([...LIVE_SESSION_STATUSES].sort()).toEqual([
      'pausing',
      'provisioning',
      'queued',
      'resuming',
      'running',
      'stopping',
    ]);
    const all = [
      'queued',
      'provisioning',
      'running',
      'pausing',
      'paused',
      'paused_by_budget',
      'resuming',
      'stopping',
      'stopped',
      'completed',
      'failed',
      'cancelled',
      'finished',
      'reclaimed',
      'interrupted',
    ];
    const list = JSON.stringify({
      items: all.map((status, i) => ({ id: `s${i}`, status })),
      total: all.length,
    });
    expect(countLiveSessions(list)).toBe(6);
    expect(countLiveSessions('{"items":[],"total":0}')).toBe(0);
  });

  test('output that is not a session list cannot be counted', () => {
    expect(() => countLiveSessions('')).toThrow();
    expect(() => countLiveSessions('{"error":"unauthorized"}')).toThrow();
  });
});

test.describe('windows updater: checking', () => {
  test('checks 60 s after start and every 6 hours', async () => {
    const h = harness({ check: ['{"status":"up-to-date","installed":"1.0.0"}'] });
    h.updater.start();
    expect(h.timers.map(t => t.ms)).toEqual([FIRST_CHECK_DELAY_MS]);
    expect(h.helperCalls).toEqual([]);
    await h.fire(FIRST_CHECK_DELAY_MS);
    expect(h.helperCalls).toEqual([['check', '--json']]);
    expect(h.pending(CHECK_INTERVAL_MS)).toBe(1);
    await h.fire(CHECK_INTERVAL_MS);
    expect(h.helperCalls.length).toBe(2);
    expect(h.pending(CHECK_INTERVAL_MS)).toBe(1);
  });

  test('up to date and failed checks show nothing', async () => {
    for (const output of [
      '{"status":"up-to-date","installed":"1.0.0"}',
      '{"status":"error","reason":"offline"}',
      'junk',
    ]) {
      const h = harness({ check: [output] });
      h.updater.start();
      await h.fire(FIRST_CHECK_DELAY_MS);
      expect(h.notices).toEqual([]);
      expect(h.updater.menuItem()).toBeNull();
    }
  });

  test('DISABLE_AUTOUPDATER: the item says updates are off, nothing else is shown', async () => {
    const h = harness({ check: ['{"status":"disabled","source":"machine"}'] });
    h.updater.start();
    await h.fire(FIRST_CHECK_DELAY_MS);
    expect(h.notices).toEqual([]);
    expect(h.updater.menuItem()).toEqual({ label: UPDATES_DISABLED_LABEL, enabled: false });
    expect(UPDATES_DISABLED_LABEL).toBe(
      'Updates are turned off on this computer (DISABLE_AUTOUPDATER)',
    );
    // The helper decides at each check: turning the variable off later offers updates again.
    expect(h.pending(CHECK_INTERVAL_MS)).toBe(1);
  });

  test('not installed by our MSI: inactive for the rest of the run', async () => {
    const h = harness({ check: ['{"status":"not-installed"}'] });
    h.updater.start();
    await h.fire(FIRST_CHECK_DELAY_MS);
    expect(h.updater.current).toEqual({ kind: 'inactive' });
    expect(h.updater.menuItem()).toBeNull();
    expect(h.pending(CHECK_INTERVAL_MS)).toBe(0);
  });

  test('a newer version is announced once per version per run', async () => {
    const newer = AVAILABLE.replace('1.2.3', '1.3.0');
    const h = harness({ check: [AVAILABLE, AVAILABLE, newer] });
    h.updater.start();
    await h.fire(FIRST_CHECK_DELAY_MS);
    expect(h.notices.map(n => n.title)).toEqual(['Agent Harbor 1.2.3 is available']);
    expect(h.updater.menuItem()).toMatchObject({
      label: 'Install Agent Harbor 1.2.3…',
      enabled: true,
    });
    await h.fire(CHECK_INTERVAL_MS);
    expect(h.notices.length).toBe(1);
    await h.fire(CHECK_INTERVAL_MS);
    expect(h.notices.map(n => n.title)).toEqual([
      'Agent Harbor 1.2.3 is available',
      'Agent Harbor 1.3.0 is available',
    ]);
    // Nothing is downloaded before the user asks.
    expect(h.helperCalls.every(call => call[0] === 'check')).toBe(true);
    expect(h.applyStarts).toEqual([]);
  });
});

test.describe('windows updater: installing', () => {
  async function offered(options: Parameters<typeof harness>[0] = {}) {
    const h = harness(options);
    h.updater.start();
    await h.fire(FIRST_CHECK_DELAY_MS);
    return h;
  }

  test('live sessions: nothing downloaded or closed, re-offered by notification when they end', async () => {
    const h = await offered({
      sessions: [
        { daemonRunning: true, live: 2 },
        { daemonRunning: true, live: 1 },
        { daemonRunning: true, live: 0 },
      ],
    });
    await h.updater.requestInstall();
    expect(h.updater.menuItem()?.label).toBe('Update ready to install when your 2 sessions end');
    expect(h.confirmations).toEqual([]);
    expect(h.helperCalls.some(call => call[0] === 'stage')).toBe(false);

    await h.fire(SESSIONS_POLL_INTERVAL_MS);
    expect(h.updater.menuItem()?.label).toBe('Update ready to install when your session ends');
    expect(h.notices.length).toBe(1);

    await h.fire(SESSIONS_POLL_INTERVAL_MS);
    expect(h.notices.map(n => n.title)).toEqual([
      'Agent Harbor 1.2.3 is available',
      'Agent Harbor 1.2.3 is ready to install',
    ]);
    expect(h.updater.menuItem()?.label).toBe('Install Agent Harbor 1.2.3…');
    // Re-offered only: it never installs by itself.
    expect(h.helperCalls.some(call => call[0] === 'stage')).toBe(false);
    expect(h.events.filter(e => e.startsWith('quit'))).toEqual([]);
    expect(h.pending(SESSIONS_POLL_INTERVAL_MS)).toBe(0);
  });

  test('a daemon that cannot be asked counts as live', async () => {
    const h = await offered({ sessions: [new Error('daemon did not answer')] });
    await h.updater.requestInstall();
    expect(h.updater.current.kind).toBe('pending-sessions');
    expect(h.updater.menuItem()?.label).toBe('Update ready to install when your sessions end');
    expect(h.applyStarts).toEqual([]);
  });

  test('a newer version found while pending stays pending, for the newer version', async () => {
    const h = await offered({
      check: [AVAILABLE, AVAILABLE.replace('1.2.3', '1.3.0')],
      sessions: [{ daemonRunning: true, live: 1 }],
    });
    await h.updater.requestInstall();
    await h.fire(CHECK_INTERVAL_MS);
    expect(h.updater.current).toMatchObject({ kind: 'pending-sessions', version: '1.3.0' });
  });

  test('per-machine scope says Windows will ask for administrator approval', async () => {
    const h = await offered({ check: [AVAILABLE.replace('"user"', '"machine"')] });
    await h.updater.requestInstall();
    expect(h.confirmations.length).toBe(1);
    expect(h.confirmations[0]?.message).toBe('Install Agent Harbor 1.2.3?');
    expect(h.confirmations[0]?.detail).toContain('Windows will ask for administrator approval');

    const user = await offered();
    await user.updater.requestInstall();
    expect(user.confirmations[0]?.detail).not.toContain('administrator');
  });

  test('cancelling the confirmation changes nothing', async () => {
    const h = await offered({ confirm: false });
    await h.updater.requestInstall();
    expect(h.helperCalls.some(call => call[0] === 'stage')).toBe(false);
    expect(h.updater.menuItem()?.label).toBe('Install Agent Harbor 1.2.3…');
  });

  test('a staging error is shown and nothing is closed', async () => {
    const h = await offered({ stage: '{"status":"error","reason":"not enough disk space"}' });
    await h.updater.requestInstall();
    expect(h.applyStarts).toEqual([]);
    expect(h.notices.at(-1)).toEqual({
      title: 'Agent Harbor could not be updated',
      body: 'not enough disk space',
    });
    expect(h.updater.menuItem()?.label).toBe('Install Agent Harbor 1.2.3…');
    expect(h.events.filter(e => e.startsWith('quit'))).toEqual([]);
  });

  test('stage, apply, progress, then close gracefully on verified', async () => {
    const h = await offered({ sessions: [{ daemonRunning: true, live: 0 }], stopIdleDaemon: true });
    await h.updater.requestInstall();
    expect(h.helperCalls.map(call => call[0])).toEqual(['check', 'stage']);
    expect(h.applyStarts).toEqual([
      {
        helper:
          'C:\\L\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef\\ah-update-helper.exe',
        args: [
          'apply',
          '--install-dir',
          'C:\\Users\\u\\AppData\\Local\\Programs\\Agent Harbor',
          '--version',
          '1.2.3',
          '--gui-pid',
          '4242',
        ],
        // Never the installation directory.
        cwd: 'C:\\L\\Agent Harbor\\updates\\0123456789abcdef0123456789abcdef',
      },
    ]);

    await h.emit({ event: 'checking' });
    await h.emit({ event: 'downloading', received: 0, total: 400 });
    expect(h.updater.menuItem()).toEqual({
      label: 'Downloading Agent Harbor 1.2.3… 0%',
      enabled: false,
    });
    const changesBefore = h.changes();
    await h.emit({ event: 'downloading', received: 1, total: 400 });
    // The same percentage does not rebuild the menu.
    expect(h.changes()).toBe(changesBefore);
    await h.emit({ event: 'downloading', received: 200, total: 400 });
    expect(h.updater.menuItem()?.label).toBe('Downloading Agent Harbor 1.2.3… 50%');
    // Nothing is closed before `verified`.
    expect(h.events.filter(e => e.startsWith('quit') || e === 'stopIdleDaemon')).toEqual([]);

    await h.emit({ event: 'verified', version: '1.2.3' });
    expect(h.events).toEqual([
      'querySessions',
      'querySessions',
      'quitBackgroundProcess',
      'stopIdleDaemon',
      'quitApp',
    ]);
    expect(h.updater.menuItem()).toEqual({
      label: 'Installing Agent Harbor 1.2.3…',
      enabled: false,
    });
    // A `finished` while quitting leaves last-result.json for the relaunched app.
    await h.emit({ event: 'finished', status: 12, msiexecExitCode: null, reason: 'x' });
    expect(h.events).not.toContain('forgetLastResult');
  });

  test('a daemon that is not running is neither asked to stop nor waited for', async () => {
    const h = await offered({ stopIdleDaemon: true });
    await h.updater.requestInstall();
    await h.emit({ event: 'verified', version: '1.2.3' });
    expect(h.events).toEqual([
      'querySessions',
      'querySessions',
      'quitBackgroundProcess',
      'quitApp',
    ]);
  });

  test('without a normal daemon stop, an idle daemon is left running', async () => {
    const h = await offered({ sessions: [{ daemonRunning: true, live: 0 }] });
    await h.updater.requestInstall();
    await h.emit({ event: 'verified', version: '1.2.3' });
    expect(h.events).toEqual([
      'querySessions',
      'querySessions',
      'quitBackgroundProcess',
      'quitApp',
    ]);
  });

  test('sessions started during the download: nothing is closed and the update waits', async () => {
    const h = await offered({
      sessions: [
        { daemonRunning: true, live: 0 },
        { daemonRunning: true, live: 1 },
      ],
      stopIdleDaemon: true,
    });
    await h.updater.requestInstall();
    await h.emit({ event: 'verified', version: '1.2.3' });
    expect(h.events).toEqual(['querySessions', 'querySessions']);
    expect(h.updater.menuItem()?.label).toBe('Update ready to install when your session ends');
    // The helper gives up after its wait; this run already explained, so the
    // next start does not report the abandoned attempt.
    const noticesBefore = h.notices.length;
    await h.emit({
      event: 'finished',
      status: APPLY_STATUS.processesStillRunning,
      msiexecExitCode: null,
      reason: 'Agent Harbor.exe is still running',
    });
    expect(h.notices.length).toBe(noticesBefore);
    expect(h.events.filter(e => e === 'forgetLastResult').length).toBe(1);
    await h.fire(LAST_RESULT_SETTLE_MS);
    expect(h.events.filter(e => e === 'forgetLastResult').length).toBe(2);
    expect(h.updater.current.kind).toBe('pending-sessions');
  });

  test('a failure before verified is shown and nothing is closed', async () => {
    const h = await offered();
    await h.updater.requestInstall();
    await h.emit({ event: 'downloading', received: 10, total: 400 });
    await h.emit({
      event: 'finished',
      status: APPLY_STATUS.refusedVerification,
      msiexecExitCode: null,
      reason: 'the package signature is not Agent Harbor’s',
    });
    expect(h.notices.at(-1)).toEqual({
      title: 'Agent Harbor could not be updated',
      body: 'the package signature is not Agent Harbor’s',
    });
    expect(h.events.filter(e => e.startsWith('quit'))).toEqual([]);
    expect(h.updater.menuItem()?.label).toBe('Install Agent Harbor 1.2.3…');
  });

  test('a helper that exits without a result before verified is an error', async () => {
    const h = await offered();
    await h.updater.requestInstall();
    await h.exit(1);
    expect(h.notices.at(-1)?.body).toBe('the update helper stopped (exit 1)');
    expect(h.updater.current.kind).toBe('available');
    expect(h.events.filter(e => e.startsWith('quit'))).toEqual([]);
  });

  test('checks are skipped while an install runs', async () => {
    const h = await offered();
    await h.updater.requestInstall();
    const calls = h.helperCalls.length;
    await h.updater.check();
    expect(h.helperCalls.length).toBe(calls);
  });
});

test.describe('windows updater: after the relaunch', () => {
  async function withUpdatesDir<T>(run: (dir: string) => Promise<T>): Promise<T> {
    const dir = await mkdtemp(join(tmpdir(), 'windows-updater-test-'));
    try {
      return await run(dir);
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  }

  const realFs: UpdatesFs = {
    readFile: path => readFile(path, 'utf8'),
    readdir: path => readdir(path),
    isPlainDirectory: async path => {
      const stats = await lstat(path);
      return stats.isDirectory() && !stats.isSymbolicLink();
    },
    removeFile: path => rm(path),
    removeTree: path => rm(path, { recursive: true }),
  };

  function memory() {
    let value: string | null = null;
    return { get: () => value, set: (v: string) => void (value = v) };
  }

  test('"Updated to <ver>" once, and the result file is removed', async () => {
    await withUpdatesDir(async dir => {
      const result = {
        version: '1.2.3',
        status: 0,
        msiexecExitCode: 0,
        restartRequired: false,
        log: null,
        reason: null,
        finishedAt: '2026-11-26T10:00:00Z',
      };
      await writeFile(join(dir, 'last-result.json'), JSON.stringify(result));
      const notices: UpdaterNotice[] = [];
      const seen = memory();
      expect(await reportLastResult(dir, realFs, seen, n => notices.push(n), quiet)).toBeNull();
      expect(notices).toEqual([
        { title: 'Updated to 1.2.3', body: 'Agent Harbor 1.2.3 is installed.' },
      ]);
      expect(await readdir(dir)).toEqual([]);

      // The same result again (the file could not be removed last time) is not shown.
      await writeFile(join(dir, 'last-result.json'), JSON.stringify(result));
      await reportLastResult(dir, realFs, seen, n => notices.push(n), quiet);
      expect(notices.length).toBe(1);
      expect(await readdir(dir)).toEqual([]);
    });
  });

  test('a failure names its log, and the log’s directory is kept this run', async () => {
    await withUpdatesDir(async dir => {
      const privateDir = join(dir, 'ABCDEF0123456789abcdef0123456789');
      await writeFile(
        join(dir, 'last-result.json'),
        JSON.stringify({
          version: '1.2.3',
          status: 13,
          msiexecExitCode: 1603,
          restartRequired: false,
          log: join(privateDir, 'msiexec.log'),
          reason: null,
          finishedAt: '2026-11-26T10:00:00Z',
        }),
      );
      const notices: UpdaterNotice[] = [];
      const keep = await reportLastResult(dir, realFs, memory(), n => notices.push(n), quiet);
      expect(keep).toBe('ABCDEF0123456789abcdef0123456789');
      expect(notices).toEqual([
        {
          title: 'Agent Harbor could not be updated to 1.2.3',
          body: `Windows Installer exited with 1603. Log: ${join(privateDir, 'msiexec.log')}`,
        },
      ]);
    });
  });

  test('a restart-required result says so; a malformed one is removed silently', async () => {
    await withUpdatesDir(async dir => {
      await writeFile(
        join(dir, 'last-result.json'),
        JSON.stringify({ version: '2.0.0', status: 0, restartRequired: true, finishedAt: 't' }),
      );
      const notices: UpdaterNotice[] = [];
      await reportLastResult(dir, realFs, memory(), n => notices.push(n), quiet);
      expect(notices[0]?.body).toContain('Restart Windows');

      await writeFile(join(dir, 'last-result.json'), '{oops');
      await reportLastResult(dir, realFs, memory(), n => notices.push(n), quiet);
      expect(notices.length).toBe(1);
      expect(await readdir(dir)).toEqual([]);
    });
  });

  test('no updates directory: nothing to report or remove', async () => {
    await withUpdatesDir(async dir => {
      const missing = join(dir, 'missing');
      expect(await reportLastResult(missing, realFs, memory(), () => undefined, quiet)).toBeNull();
      expect(await removeStaleHelperDirectories(missing, realFs, quiet)).toEqual([]);
    });
  });

  test('only stale <32 hex> directories are removed, never anything else', async () => {
    await withUpdatesDir(async root => {
      const updates = join(root, 'updates');
      const outside = join(root, 'outside');
      await mkdir(outside, { recursive: true });
      await writeFile(join(outside, 'keep.txt'), 'x');
      await mkdir(updates, { recursive: true });

      const stale = '0123456789abcdef0123456789abcdef';
      const running = 'fedcba9876543210fedcba9876543210';
      const kept = '11111111111111111111111111111111';
      const noHelper = '22222222222222222222222222222222';
      for (const name of [stale, running, kept]) {
        await mkdir(join(updates, name));
        await writeFile(join(updates, name, 'ah-update-helper.exe'), 'MZ');
        await writeFile(join(updates, name, 'AgentHarbor-1.2.3-x64.msi'), 'msi');
      }
      await mkdir(join(updates, noHelper));
      // Not ours: wrong names, a file with the right name, a link with the right name.
      await mkdir(join(updates, 'not-a-private-dir'));
      await mkdir(join(updates, '0123456789abcdef0123456789abcde')); // 31 digits
      await writeFile(join(updates, '33333333333333333333333333333333'), 'file');
      await symlink(outside, join(updates, '44444444444444444444444444444444'));
      await writeFile(join(updates, 'last-result.json'), '{}');

      const fs: UpdatesFs = {
        ...realFs,
        // Windows refuses to delete the image of a running process.
        removeFile: async path => {
          if (path === join(updates, running, 'ah-update-helper.exe')) {
            throw Object.assign(new Error('EBUSY: resource busy or locked'), { code: 'EBUSY' });
          }
          return realFs.removeFile(path);
        },
      };
      const removed = await removeStaleHelperDirectories(updates, fs, quiet, new Set([kept]));
      expect(removed.sort()).toEqual([stale, noHelper].sort());
      expect((await readdir(updates)).sort()).toEqual(
        [
          running,
          kept,
          'not-a-private-dir',
          '0123456789abcdef0123456789abcde',
          '33333333333333333333333333333333',
          '44444444444444444444444444444444',
          'last-result.json',
        ].sort(),
      );
      // The running helper's directory is untouched, and the link's target too.
      expect((await readdir(join(updates, running))).sort()).toEqual([
        'AgentHarbor-1.2.3-x64.msi',
        'ah-update-helper.exe',
      ]);
      expect((await stat(join(outside, 'keep.txt'))).isFile()).toBe(true);
    });
  });
});
