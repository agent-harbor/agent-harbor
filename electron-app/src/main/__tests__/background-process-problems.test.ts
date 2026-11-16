/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * gui_reports_missing_background_process, the main-process part
 * (specs/Agent-Harbor-GUI.md § "Background Process Problems", Tests).
 *
 * A packaged app reports a missing, failed or stopped Background Process
 * (`ah-background`) with a one-time notification, a record file and the
 * Help → "Background Process Status…" dialog. This test runs the app's real
 * start-up code (`startBackgroundProcess`, the status module and
 * `createApplicationMenu`) against fake packaged layouts.
 *
 * What is real: the layouts are real directory trees in a temporary
 * directory (a macOS app with its LoginItems bundle, and `resources/cli/`
 * trees for Linux and Windows); the fake `ah-background` is a real POSIX shell
 * script that the module really spawns, detached, and that writes a marker
 * file so a case that spawns nothing cannot pass; the record
 * (`background-process-status.json`) and the output log
 * (`logs/ah-background.log`) are real files the test reads back.
 *
 * Why the mocks are allowed:
 * - `electron` is replaced by a stub (`app.isPackaged`, `app.getPath`,
 *   `before-quit`, and recorders for `Notification`, `dialog.showMessageBox`,
 *   `clipboard.writeText`, `shell.openExternal` and `Menu`). The `unit`
 *   Playwright project has no Electron runtime, and Playwright cannot drive
 *   the electron-builder builds at all, because their hardened fuses turn off
 *   the Node inspector (spec B10). The packaged-build check
 *   (scripts/check-gui-reports-missing-background-process.sh) covers the real
 *   Electron app.
 * - `onboarding-wizard/wizard-window`, which `menu.ts` imports for its "Run
 *   Setup Wizard" item, is replaced by an inert stub: it pulls in
 *   electron-store and the wizard's IPC, which have nothing to do with these
 *   rules and need a running Electron.
 * - `execFile` is a recorder that never runs: in a packaged app it would run
 *   `ah-background install`, which writes the user's login registration
 *   (blast-radius containment); here the "binary" is a test script, and
 *   running it twice would blur the marker count. The same recorder answers
 *   `systemctl --user show agent-harbor-background.service` for the
 *   AppImage's login unit (§ Detection, "The AppImage's login unit") with
 *   the properties a case sets: the real `systemctl` would read the
 *   developer's own user manager, whose unit this test must neither depend
 *   on nor start. `install`'s `running: yes` answer is how the real
 *   `install` reports a started unit. `spawn` is the real one,
 *   wrapped only to refuse any path outside the test's temporary directory
 *   and to remember the child for clean-up.
 * - The startup window is injected (200 ms) instead of 10 s (duration).
 *
 * The process cases need a POSIX shell and run on macOS and Linux; the layout
 * and record cases run everywhere.
 */

import { test, expect, type TestInfo } from '@playwright/test';
import { spawn, type ChildProcess } from 'child_process';
import { build } from 'esbuild';
import { appendFileSync, mkdirSync } from 'fs';
import { chmod, mkdir, mkdtemp, readFile, rm, stat, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join, resolve } from 'path';
import { pathToFileURL } from 'url';

// ============================================================================
// The module under test, bundled with the stubs
// ============================================================================

const SOURCE_DIR = join(process.cwd(), 'src/main');
const STARTUP_WINDOW_MS = 200;
const VERSION = '0.6.17 (abcdef12)';
const OTHER_VERSION = '0.6.18 (12345678)';

const TITLES = {
  missing: 'Agent Harbor Background Process is missing',
  'failed-to-start': 'Agent Harbor Background Process could not start',
  exited: 'Agent Harbor Background Process stopped',
} as const;

/** The `missing` body, verbatim from the spec, for a given `{icon}`. */
const missingBody = (icon: string) =>
  `This copy of Agent Harbor is incomplete, so the ${icon}, the launcher shortcuts and voice entry are unavailable. Reinstall Agent Harbor to restore them. Details: Help → Background Process Status.`;

type Listener = (...args: unknown[]) => void;

interface RecordedNotification {
  title: string;
  body: string;
  urgency?: string;
  silent?: boolean;
  click(): void;
}

/** The `electron` stub's state, shared with the bundle through `globalThis`. */
interface ElectronStub {
  app: {
    isPackaged: boolean;
    name: string;
    userData: string;
    listeners: Map<string, Listener[]>;
    focused: number;
    getPath(name: string): string;
    on(event: string, listener: Listener): void;
    emit(event: string): void;
    focus(): void;
  };
  notifications: RecordedNotification[];
  dialogs: Array<Record<string, unknown>>;
  dialogResponse: number;
  clipboard: string[];
  opened: string[];
  menus: Array<Array<Record<string, unknown>>>;
}

function newElectronStub(userData: string): ElectronStub {
  const app: ElectronStub['app'] = {
    isPackaged: true,
    name: 'Agent Harbor',
    userData,
    listeners: new Map(),
    focused: 0,
    getPath(name: string) {
      if (name !== 'userData') throw new Error(`unexpected app.getPath(${name})`);
      return this.userData;
    },
    on(event, listener) {
      this.listeners.set(event, [...(this.listeners.get(event) ?? []), listener]);
    },
    emit(event) {
      for (const listener of this.listeners.get(event) ?? []) listener();
    },
    focus() {
      this.focused += 1;
    },
  };
  return {
    app,
    notifications: [],
    dialogs: [],
    dialogResponse: 2,
    clipboard: [],
    opened: [],
    menus: [],
  };
}

const ELECTRON_STUB_SOURCE = `
const stub = () => globalThis.__backgroundProcessProblemsStub;
export const app = new Proxy({}, { get: (_t, key) => {
  const value = stub().app[key];
  return typeof value === 'function' ? value.bind(stub().app) : value;
} });
export class Notification {
  static isSupported() { return true; }
  constructor(options) { this.options = options; this.listeners = {}; }
  on(event, listener) { (this.listeners[event] ??= []).push(listener); }
  emit(event, ...args) { for (const l of this.listeners[event] ?? []) l(...args); }
  show() {
    stub().notifications.push({ ...this.options, click: () => this.emit('click') });
    this.emit('show');
  }
}
export const BrowserWindow = { getAllWindows: () => [] };
export const dialog = { showMessageBox: async options => {
  stub().dialogs.push(options);
  return { response: stub().dialogResponse };
} };
export const clipboard = { writeText: text => { stub().clipboard.push(text); } };
export const shell = { openExternal: async url => { stub().opened.push(url); } };
export const Menu = {
  buildFromTemplate: template => { stub().menus.push(template); return {}; },
  setApplicationMenu: () => {},
};
`;

interface ProblemRecord {
  schemaVersion: number;
  problem: null | {
    state: string;
    expectedPath: string;
    spawnError: { code: string; message: string } | null;
    exitCode: number | null;
    signal: string | null;
    ranForMs: number | null;
    detectedAt: string;
    consecutiveFailures: number;
    appVersion: string;
    lastOutput: string[];
    logPath: string;
  };
  lastHealthyAt: string | null;
  notified: string[];
}

interface Layout {
  isPackaged: boolean;
  platform: NodeJS.Platform;
  resourcesPath: string;
}

interface StatusHandle {
  recordPath: string;
  logPath: string;
  whenIdle(): Promise<void>;
  showDialog(): Promise<void>;
}

interface BundledModule {
  startBackgroundProcess(options: {
    ahBinary: string;
    appBinary?: string;
    layout?: Layout;
    userDataDir?: string;
    appVersion?: string;
    startupWindowMs?: number;
    spawnImpl?: unknown;
    execFileImpl?: unknown;
    logger?: Pick<Console, 'log' | 'warn' | 'error'>;
    environment?: Record<string, string | undefined>;
  }): StatusHandle | null;
  getBackgroundProcessBinaryPath(layout: Layout): string | null;
  createApplicationMenu(actions: {
    openAccountLimits: () => void;
    showBackgroundProcessStatus?: () => void;
  }): void;
}

let bundleUrl: string | null = null;
let bundleDir: string | null = null;

/** Bundle once per worker; each launch imports a fresh copy of the bundle. */
async function bundle(): Promise<string> {
  if (bundleUrl) return bundleUrl;
  bundleDir = await mkdtemp(join(tmpdir(), 'bpp-bundle-'));
  const electronStub = join(bundleDir, 'electron-stub.mjs');
  const wizardStub = join(bundleDir, 'wizard-stub.mjs');
  const entry = join(bundleDir, 'entry.ts');
  await writeFile(electronStub, ELECTRON_STUB_SOURCE);
  await writeFile(wizardStub, 'export async function showWizard() {}\n');
  await writeFile(
    entry,
    [
      `export { startBackgroundProcess, getBackgroundProcessBinaryPath } from ${JSON.stringify(join(SOURCE_DIR, 'background-process.ts'))};`,
      `export { createApplicationMenu } from ${JSON.stringify(join(SOURCE_DIR, 'menu.ts'))};`,
    ].join('\n'),
  );
  const outfile = join(bundleDir, 'bundle.mjs');
  await build({
    entryPoints: [entry],
    outfile,
    bundle: true,
    platform: 'node',
    format: 'esm',
    target: 'node20',
    logLevel: 'silent',
    plugins: [
      {
        name: 'background-process-problems-stubs',
        setup(buildApi) {
          buildApi.onResolve({ filter: /^electron$/ }, () => ({ path: electronStub }));
          buildApi.onResolve({ filter: /onboarding-wizard\/wizard-window$/ }, () => ({
            path: wizardStub,
          }));
        },
      },
    ],
  });
  bundleUrl = pathToFileURL(outfile).href;
  return bundleUrl;
}

let launchCounter = 0;

/** A fresh module instance, as a new app launch has. */
async function launchModule(): Promise<BundledModule> {
  launchCounter += 1;
  return (await import(`${await bundle()}?launch=${launchCounter}`)) as BundledModule;
}

test.afterAll(async () => {
  if (bundleDir) await rm(bundleDir, { recursive: true, force: true });
});

// ============================================================================
// Fixtures: temporary layouts, scripts and a per-test log
// ============================================================================

const POSIX = process.platform !== 'win32';

interface Fixture {
  root: string;
  userData: string;
  stub: ElectronStub;
  warnings: string[];
  spawned: ChildProcess[];
  installs: string[][];
  /** `systemctl` calls the GUI made (the unit-state check). */
  systemctlCalls: string[][];
  /** `install`'s stdout, and what `systemctl --user show` answers (null: it fails). */
  answers: { install: string; systemctlShow: string | null };
  log(line: string): void;
  logger: Pick<Console, 'log' | 'warn' | 'error'>;
  /** A fake macOS app; the LoginItems bundle exists, its binary does not. */
  macLayout(): Promise<{ layout: Layout; binary: string }>;
  /** A fake `resources/cli/` tree for Linux or Windows, without the binary. */
  cliLayout(platform: 'linux' | 'win32'): Promise<{ layout: Layout; binary: string }>;
  /** Write the fake `ah-background`: a marker line, then `body`. */
  script(binary: string, body: string, executable?: boolean): Promise<string>;
  markerLines(marker: string): Promise<string[]>;
  launch(
    layout: Layout,
    options?: { appVersion?: string; environment?: Record<string, string | undefined> },
  ): Promise<{ status: StatusHandle | null; module: BundledModule }>;
  record(): Promise<ProblemRecord | null>;
  waitForRecord(predicate: (record: ProblemRecord) => boolean): Promise<ProblemRecord>;
  openStatusFromMenu(module: BundledModule, status: StatusHandle | null): Promise<void>;
}

/** Every test writes its full output to its own log file, printed on failure. */
function testLogPath(testInfo: TestInfo): string {
  const directory = resolve(process.cwd(), '..', 'target', 'test-logs');
  mkdirSync(directory, { recursive: true });
  const slug = testInfo.title.replace(/[^a-z0-9]+/gi, '-').slice(0, 60);
  return join(directory, `background-process-problems-${slug}-${process.pid}-${Date.now()}.log`);
}

async function withFixture(run: (fixture: Fixture) => Promise<void>): Promise<void> {
  const testInfo = test.info();
  const root = await mkdtemp(join(tmpdir(), 'bpp-test-'));
  const userData = join(root, 'userData');
  const stub = newElectronStub(userData);
  (globalThis as Record<string, unknown>).__backgroundProcessProblemsStub = stub;
  const logPath = testLogPath(testInfo);
  const log = (line: string) => appendFileSync(logPath, `${line}\n`);
  const warnings: string[] = [];
  const spawned: ChildProcess[] = [];
  const statuses: StatusHandle[] = [];
  const installs: string[][] = [];
  const systemctlCalls: string[][] = [];
  const answers: Fixture['answers'] = {
    install: 'install recorded by the test',
    systemctlShow: null,
  };
  const format = (args: unknown[]) =>
    args.map(arg => (arg instanceof Error ? arg.stack : String(arg))).join(' ');
  const logger = {
    log: (...args: unknown[]) => log(`log: ${format(args)}`),
    warn: (...args: unknown[]) => {
      warnings.push(format(args));
      log(`warn: ${format(args)}`);
    },
    error: (...args: unknown[]) => log(`error: ${format(args)}`),
  };
  // notifications.ts logs through the global console ("Notification shown").
  const original = { log: console.log, warn: console.warn, error: console.error };
  console.log = (...args: unknown[]) => log(`console.log: ${format(args)}`);
  console.warn = (...args: unknown[]) => log(`console.warn: ${format(args)}`);
  console.error = (...args: unknown[]) => log(`console.error: ${format(args)}`);

  const spawnImpl = (file: string, args: string[], options: Record<string, unknown>) => {
    // Containment: only a script this test wrote may ever run.
    if (!resolve(file).startsWith(root)) throw new Error(`refusing to spawn ${file}`);
    const child = spawn(file, args, options);
    spawned.push(child);
    return child;
  };
  const execFileImpl = (
    file: string,
    args: string[],
    _options: unknown,
    callback: (error: Error | null, stdout: string, stderr: string) => void,
  ) => {
    if (file === 'systemctl') {
      systemctlCalls.push(args);
      if (answers.systemctlShow === null) {
        callback(new Error('Failed to connect to bus'), '', 'Failed to connect to bus');
      } else {
        callback(null, answers.systemctlShow, '');
      }
      return;
    }
    installs.push([file, ...args]);
    callback(null, answers.install, '');
  };

  const fixture: Fixture = {
    root,
    userData,
    stub,
    warnings,
    spawned,
    installs,
    systemctlCalls,
    answers,
    log,
    logger,
    async macLayout() {
      const app = join(root, 'mac', 'Agent Harbor.app');
      const resourcesPath = join(app, 'Contents', 'Resources');
      const macos = join(
        app,
        'Contents',
        'Library',
        'LoginItems',
        'Agent Harbor Background Process.app',
        'Contents',
        'MacOS',
      );
      await mkdir(resourcesPath, { recursive: true });
      await mkdir(macos, { recursive: true });
      return {
        layout: { isPackaged: true, platform: 'darwin', resourcesPath },
        binary: join(macos, 'ah-background'),
      };
    },
    async cliLayout(platform) {
      const resourcesPath = join(root, platform, 'resources');
      await mkdir(join(resourcesPath, 'cli'), { recursive: true });
      const name = platform === 'win32' ? 'ah-background.exe' : 'ah-background';
      return {
        layout: { isPackaged: true, platform, resourcesPath },
        binary: join(resourcesPath, 'cli', name),
      };
    },
    async script(binary, body, executable = true) {
      const marker = join(root, `marker-${Math.random().toString(16).slice(2)}`);
      await writeFile(binary, `#!/bin/sh\necho "ran $$" >> ${JSON.stringify(marker)}\n${body}\n`);
      await chmod(binary, executable ? 0o755 : 0o644);
      return marker;
    },
    async markerLines(marker) {
      try {
        return (await readFile(marker, 'utf8')).split('\n').filter(Boolean);
      } catch {
        return [];
      }
    },
    async launch(layout, options = {}) {
      stub.app.isPackaged = layout.isPackaged;
      stub.app.listeners = new Map();
      const module = await launchModule();
      const status = module.startBackgroundProcess({
        ahBinary: join(root, 'ah'),
        appBinary: join(root, 'agent-harbor'),
        layout,
        appVersion: options.appVersion ?? VERSION,
        startupWindowMs: STARTUP_WINDOW_MS,
        spawnImpl,
        execFileImpl,
        logger,
        environment: options.environment,
      });
      if (status) statuses.push(status);
      return { status, module };
    },
    async record() {
      try {
        return JSON.parse(
          await readFile(join(userData, 'background-process-status.json'), 'utf8'),
        ) as ProblemRecord;
      } catch (error) {
        if ((error as NodeJS.ErrnoException).code === 'ENOENT') return null;
        throw error;
      }
    },
    async waitForRecord(predicate) {
      const deadline = Date.now() + 10_000;
      for (;;) {
        const record = await fixture.record();
        if (record && predicate(record)) return record;
        if (Date.now() > deadline) {
          throw new Error(`record never matched; last: ${JSON.stringify(record)}`);
        }
        await new Promise(r => setTimeout(r, 20));
      }
    },
    async openStatusFromMenu(module, status) {
      module.createApplicationMenu({
        openAccountLimits: () => {},
        showBackgroundProcessStatus: status ? () => void status.showDialog() : undefined,
      });
      const template = stub.menus[stub.menus.length - 1];
      const help = template.find(menu => menu.label === 'Help') as {
        submenu: Array<{ label?: string; click?: () => void }>;
      };
      const labels = help.submenu.map(item => item.label);
      const index = labels.indexOf('Background Process Status…');
      expect(index, 'the Help menu has Background Process Status…').toBeGreaterThanOrEqual(0);
      expect(labels[index + 1], 'it sits right above Report Issue').toBe('Report Issue');
      const dialogs = stub.dialogs.length;
      help.submenu[index].click!();
      await expect.poll(() => stub.dialogs.length).toBe(dialogs + 1);
    },
  };

  try {
    await run(fixture);
  } catch (error) {
    const size = (await stat(logPath).catch(() => null))?.size ?? 0;
    console.error = original.error;
    console.error(`[background-process-problems] full log: ${logPath} (${size} bytes)`);
    throw error;
  } finally {
    // Clean-up is an app quit: a child still running is killed, and its exit,
    // seen after `before-quit`, is not recorded into a directory being removed.
    stub.app.emit('before-quit');
    for (const child of spawned) {
      if (child.exitCode === null && child.signalCode === null && child.pid) {
        try {
          process.kill(-child.pid, 'SIGKILL');
        } catch {
          // Already gone.
        }
        await new Promise(r =>
          child.exitCode === null && child.signalCode === null ? child.once('exit', r) : r(null),
        );
      }
    }
    await Promise.all(statuses.map(status => status.whenIdle()));
    Object.assign(console, original);
    await rm(root, { recursive: true, force: true });
  }
}

const lastDialog = (stub: ElectronStub) =>
  stub.dialogs[stub.dialogs.length - 1] as { message: string; detail: string; buttons: string[] };

/** The detail's `Label:` lines, in order. */
const detailLabels = (detail: string) =>
  detail
    .split('\n')
    .map(line => /^([A-Z][a-z]+(?: [a-z]+)*):/.exec(line)?.[1])
    .filter(Boolean);

const sleep = (ms: number) => new Promise(r => setTimeout(r, ms));

// The verification name the spec and the milestone give this test.
test.describe('gui_reports_missing_background_process', () => {
  // ============================================================================
  // Layout and record cases (every platform)
  // ============================================================================

  test.describe('missing binary', () => {
    test('a missing ah-background in the macOS layout notifies once, records it and shows it', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const { status, module } = await f.launch(layout);

        // (11) Startup did not wait: nothing is shown or written yet.
        expect(status).not.toBeNull();
        expect(f.stub.notifications).toHaveLength(0);
        expect(await f.record()).toBeNull();

        await status!.whenIdle();
        // (1) Exactly one notification, verbatim, with the macOS icon name.
        expect(f.stub.notifications).toHaveLength(1);
        expect(f.stub.notifications[0]).toMatchObject({
          title: TITLES.missing,
          body: missingBody('menu-bar icon'),
          urgency: 'normal',
        });
        // No `silent` override: showNotification's default (sound on).
        expect(f.stub.notifications[0].silent).toBe(false);
        // No spawn and no install.
        expect(f.spawned).toHaveLength(0);
        expect(f.installs).toHaveLength(0);
        expect(f.warnings[0]).toContain('ah-background not found');

        const record = (await f.record())!;
        expect(binary).toContain(
          'Agent Harbor.app/Contents/Library/LoginItems/Agent Harbor Background Process.app/Contents/MacOS/ah-background',
        );
        expect(record).toMatchObject({
          schemaVersion: 1,
          problem: {
            state: 'missing',
            expectedPath: binary,
            spawnError: null,
            exitCode: null,
            signal: null,
            ranForMs: null,
            consecutiveFailures: 1,
            appVersion: VERSION,
            lastOutput: [],
            logPath: join(f.userData, 'logs', 'ah-background.log'),
          },
          lastHealthyAt: null,
          notified: [`${VERSION}|missing`],
        });
        expect(record.problem!.detectedAt).toMatch(
          /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}[+-]\d\d:\d\d$/,
        );
        expect(Number.isNaN(Date.parse(record.problem!.detectedAt))).toBe(false);

        // The dialog, opened from the Help menu, has every field for `missing`.
        await f.openStatusFromMenu(module, status);
        const dialog = lastDialog(f.stub);
        expect(dialog.message).toBe(TITLES.missing);
        expect(dialog.buttons).toEqual(['Copy Details', 'Report Issue', 'Close']);
        expect(dialog.detail.split('\n')[0]).toBe('Reinstall Agent Harbor.');
        expect(detailLabels(dialog.detail)).toEqual([
          'State',
          'Expected path',
          'Detected',
          'Consecutive failures',
          'App version',
          'Log',
        ]);
        expect(dialog.detail).toContain(`State: missing`);
        expect(dialog.detail).toContain(`Expected path: ${binary}`);
        expect(dialog.detail).toContain(`Detected: ${record.problem!.detectedAt}`);
        expect(dialog.detail).toContain('Consecutive failures: 1');
        expect(dialog.detail).toContain(`App version: ${VERSION}`);
        expect(dialog.detail).toContain(`Log: ${join(f.userData, 'logs', 'ah-background.log')}`);
      });
    });

    for (const platform of ['linux', 'win32'] as const) {
      test(`a missing ah-background in the ${platform} resources/cli layout says tray icon`, async () => {
        await withFixture(async f => {
          const { layout, binary } = await f.cliLayout(platform);
          const { status } = await f.launch(layout);
          expect(f.stub.notifications).toHaveLength(0);
          await status!.whenIdle();
          expect(f.stub.notifications).toHaveLength(1);
          expect(f.stub.notifications[0]).toMatchObject({
            title: TITLES.missing,
            body: missingBody('tray icon'),
          });
          expect(f.spawned).toHaveLength(0);
          expect(f.installs).toHaveLength(0);
          const record = (await f.record())!;
          expect(record.problem).toMatchObject({ state: 'missing', expectedPath: binary });
          expect(
            binary.endsWith(
              join(
                'resources',
                'cli',
                platform === 'win32' ? 'ah-background.exe' : 'ah-background',
              ),
            ),
          ).toBe(true);
          await status!.showDialog();
          expect(detailLabels(lastDialog(f.stub).detail)).toEqual([
            'State',
            'Expected path',
            'Detected',
            'Consecutive failures',
            'App version',
            'Log',
          ]);
        });
      });
    }

    test('a second launch of the same version does not notify again, another version does', async () => {
      await withFixture(async f => {
        const { layout } = await f.macLayout();
        const first = await f.launch(layout);
        await first.status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(1);

        // (2) A fresh module, the same userData and version: no notification.
        const second = await f.launch(layout);
        await second.status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(1);
        let record = (await f.record())!;
        expect(record.problem!.consecutiveFailures).toBe(2);
        expect(record.notified).toEqual([`${VERSION}|missing`]);

        // Another version notifies exactly once, and the old key is dropped.
        const third = await f.launch(layout, { appVersion: OTHER_VERSION });
        await third.status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(2);
        expect(f.stub.notifications[1].title).toBe(TITLES.missing);
        record = (await f.record())!;
        expect(record.problem!.consecutiveFailures).toBe(3);
        expect(record.problem!.appVersion).toBe(OTHER_VERSION);
        expect(record.notified).toEqual([`${OTHER_VERSION}|missing`]);
      });
    });

    test('an unusable record file is treated as empty and overwritten', async () => {
      await withFixture(async f => {
        const { layout } = await f.macLayout();
        for (const content of [
          'not json',
          JSON.stringify({ schemaVersion: 2, problem: null, lastHealthyAt: null, notified: [] }),
          JSON.stringify({ schemaVersion: 1, problem: { state: 'bogus' }, notified: [] }),
        ]) {
          await mkdir(f.userData, { recursive: true });
          await writeFile(join(f.userData, 'background-process-status.json'), content);
          const notificationsBefore = f.stub.notifications.length;
          const { status } = await f.launch(layout);
          await status!.whenIdle();
          const record = (await f.record())!;
          expect(record.schemaVersion).toBe(1);
          // The count starts over and, with no `notified` key left, it notifies.
          expect(record.problem!.consecutiveFailures).toBe(1);
          expect(f.stub.notifications.length).toBe(notificationsBefore + 1);
        }
      });
    });

    test('the dialog copies exactly its detail, opens the issues page and the notification click opens it', async () => {
      await withFixture(async f => {
        const { layout } = await f.macLayout();
        const { status } = await f.launch(layout);
        await status!.whenIdle();

        f.stub.dialogResponse = 0; // Copy Details
        await status!.showDialog();
        expect(f.stub.clipboard).toEqual([lastDialog(f.stub).detail]);

        f.stub.dialogResponse = 1; // Report Issue
        await status!.showDialog();
        expect(f.stub.opened).toEqual(['https://github.com/agent-harbor/agent-harbor/issues']);

        f.stub.dialogResponse = 2; // Close
        const dialogs = f.stub.dialogs.length;
        const focused = f.stub.app.focused;
        f.stub.notifications[0].click();
        await expect.poll(() => f.stub.dialogs.length).toBe(dialogs + 1);
        expect(lastDialog(f.stub).message).toBe(TITLES.missing);
        if (process.platform === 'darwin') expect(f.stub.app.focused).toBe(focused + 1);
        expect(f.stub.clipboard).toHaveLength(1);
        expect(f.stub.opened).toHaveLength(1);
      });
    });

    test('an unpackaged run only warns: no notification, no record and no menu item', async () => {
      await withFixture(async f => {
        // (10) The development fallbacks must find nothing a real binary could be.
        const previous = process.env.AH_BACKGROUND_BIN;
        process.env.AH_BACKGROUND_BIN = join(f.root, 'no-such-ah-background');
        try {
          const { layout } = await f.macLayout();
          const { status, module } = await f.launch({ ...layout, isPackaged: false });
          expect(status).toBeNull();
          await sleep(STARTUP_WINDOW_MS);
          expect(f.warnings).toEqual([
            '[background] ah-background not found; the tray icon and launcher hotkeys are unavailable',
          ]);
          expect(f.stub.notifications).toHaveLength(0);
          expect(f.stub.app.listeners.size).toBe(0);
          expect(f.spawned).toHaveLength(0);
          expect(await f.record()).toBeNull();
          module.createApplicationMenu({ openAccountLimits: () => {} });
          const help = f.stub.menus[0].find(menu => menu.label === 'Help') as {
            submenu: Array<{ label?: string }>;
          };
          expect(help.submenu.map(item => item.label)).not.toContain('Background Process Status…');
          expect(help.submenu.map(item => item.label)).toContain('Report Issue');
        } finally {
          if (previous === undefined) delete process.env.AH_BACKGROUND_BIN;
          else process.env.AH_BACKGROUND_BIN = previous;
        }
      });
    });

    test('getBackgroundProcessBinaryPath resolves each packaged layout', async () => {
      const module = await launchModule();
      expect(
        module.getBackgroundProcessBinaryPath({
          isPackaged: true,
          platform: 'darwin',
          resourcesPath: join('/A', 'Agent Harbor.app', 'Contents', 'Resources'),
        }),
      ).toBe(
        join(
          '/A',
          'Agent Harbor.app',
          'Contents',
          'Library',
          'LoginItems',
          'Agent Harbor Background Process.app',
          'Contents',
          'MacOS',
          'ah-background',
        ),
      );
      expect(
        module.getBackgroundProcessBinaryPath({
          isPackaged: true,
          platform: 'linux',
          resourcesPath: join('/opt', 'r'),
        }),
      ).toBe(join('/opt', 'r', 'cli', 'ah-background'));
      expect(
        module.getBackgroundProcessBinaryPath({
          isPackaged: true,
          platform: 'win32',
          resourcesPath: join('/c', 'r'),
        }),
      ).toBe(join('/c', 'r', 'cli', 'ah-background.exe'));
    });
  });

  // ============================================================================
  // Process cases (macOS and Linux): real scripts, really spawned
  // ============================================================================

  test.describe('spawned binary', () => {
    test.skip(!POSIX, 'the fake ah-background is a POSIX shell script');

    test('a file without the execute bit fails to start with EACCES', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(binary, 'exit 0', false);
        const { status } = await f.launch(layout);
        // (3)
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'failed-to-start',
          expectedPath: binary,
          exitCode: null,
          signal: null,
          ranForMs: null,
        });
        expect(record.problem!.spawnError!.code).toBe('EACCES');
        expect(f.spawned).toHaveLength(1);
        // (12) The OS refused it, so it never ran.
        expect(await f.markerLines(marker)).toEqual([]);
        await expect.poll(() => f.stub.notifications.length).toBe(1);
        expect(f.stub.notifications[0].title).toBe(TITLES['failed-to-start']);
        expect(f.stub.notifications[0].body).toBe(
          'The menu-bar icon, the launcher shortcuts and voice entry are unavailable. Details: Help → Background Process Status.',
        );
        await status!.showDialog();
        const detail = lastDialog(f.stub).detail;
        expect(detail).toContain('Exit: spawn error EACCES: ');
        expect(detail).not.toContain('Ran for:');
        expect(detail).toContain('Last output: No output');
      });
    });

    test('an exit 3 within the window is failed-to-start with the last 20 lines', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(
          binary,
          'i=1\nwhile [ $i -le 25 ]; do echo "line $i" >&2; i=$((i+1)); done\nexit 3',
        );
        const { status } = await f.launch(layout);
        // (11) The launch returned before the child's outcome was known.
        expect(f.stub.notifications).toHaveLength(0);
        expect(await f.record()).toBeNull();

        // (4)
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'failed-to-start',
          spawnError: null,
          exitCode: 3,
          signal: null,
          consecutiveFailures: 1,
        });
        expect(record.problem!.ranForMs).toBeLessThan(STARTUP_WINDOW_MS);
        expect(record.problem!.lastOutput).toEqual(
          Array.from({ length: 20 }, (_, i) => `line ${i + 6}`),
        );
        // (12)
        expect(await f.markerLines(marker)).toHaveLength(1);
        await status!.whenIdle();
        expect(f.stub.notifications.map(n => n.title)).toEqual([TITLES['failed-to-start']]);

        // The whole output is in the real log.
        const log = await readFile(status!.logPath, 'utf8');
        expect(log).toContain('line 1\n');
        expect(log).toContain('line 25\n');

        await status!.showDialog();
        const detail = lastDialog(f.stub).detail;
        expect(detail.split('\n')[0]).toBe('Report the details below.');
        expect(detailLabels(detail)).toEqual([
          'State',
          'Expected path',
          'Exit',
          'Ran for',
          'Detected',
          'Consecutive failures',
          'App version',
          'Log',
          'Last output',
        ]);
        expect(detail).toContain('Exit: exit code 3');
        expect(detail).toMatch(/Ran for: \d+\.\d s/);
        expect(detail.endsWith(`Last output:\n${record.problem!.lastOutput.join('\n')}`)).toBe(
          true,
        );
      });
    });

    // specs/Agent-Harbor-GUI.md § "Background Process Login Start From an
    // AppImage", rule 3: on the runtime's mount the GUI starts Tier 1 through
    // the image, and this section applies with $APPIMAGE as the expected path.
    test('an AppImage starts $APPIMAGE --background-process and reports against the image', async () => {
      await withFixture(async f => {
        const appDir = join(f.root, '.mount_AgentHaQ1w2E3');
        const resourcesPath = join(appDir, 'resources');
        await mkdir(join(resourcesPath, 'cli'), { recursive: true });
        const launcher = join(resourcesPath, 'cli', 'ah-background');
        const launcherMarker = await f.script(launcher, 'exit 0');
        // The "image" is a script, as the dispatcher would run it.
        const image = join(f.root, 'Applications', 'Agent Harbor-0.6.17.AppImage');
        await mkdir(join(f.root, 'Applications'));
        const marker = await f.script(image, 'echo "arguments: $*" >&2\nexit 3');
        const layout: Layout = { isPackaged: true, platform: 'linux', resourcesPath };
        await f.launch(layout, {
          environment: { APPIMAGE: image, APPDIR: appDir, PATH: process.env['PATH'] },
        });

        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'failed-to-start',
          expectedPath: image,
          exitCode: 3,
        });
        expect(record.problem!.lastOutput).toEqual(['arguments: --background-process']);
        expect(await f.markerLines(marker)).toHaveLength(1);
        // The launcher in the GUI's own mount only registers; it is not spawned.
        expect(await f.markerLines(launcherMarker)).toEqual([]);
        expect(f.installs).toEqual([[launcher, 'install', '--appimage', image]]);
      });
    });

    // § Detection, "The AppImage's login unit": install started the unit,
    // so the GUI spawns nothing and reads the unit once when the window ends.
    test('an AppImage whose login unit runs is checked through systemctl, not spawned', async () => {
      const appImage = async (f: Fixture) => {
        const appDir = join(f.root, '.mount_AgentHaQ1w2E3');
        const resourcesPath = join(appDir, 'resources');
        await mkdir(join(resourcesPath, 'cli'), { recursive: true });
        const launcher = join(resourcesPath, 'cli', 'ah-background');
        const launcherMarker = await f.script(launcher, 'exit 0');
        await mkdir(join(f.root, 'Applications'));
        const image = join(f.root, 'Applications', 'Agent Harbor-0.6.17.AppImage');
        const imageMarker = await f.script(image, 'sleep 5');
        f.answers.install = 'ah-background install: installed\nrunning: yes\n';
        const layout: Layout = { isPackaged: true, platform: 'linux', resourcesPath };
        const environment = { APPIMAGE: image, APPDIR: appDir, PATH: process.env['PATH'] };
        return { image, layout, environment, markers: [launcherMarker, imageMarker] };
      };
      const show = (properties: string) => `${properties.split(' ').join('\n')}\n`;
      const expectedCall = [
        '--user',
        'show',
        'agent-harbor-background.service',
        '--property=ActiveState,Result,ExecMainCode,ExecMainStatus',
      ];

      // Active: healthy.
      await withFixture(async f => {
        const { layout, environment, markers } = await appImage(f);
        f.answers.systemctlShow = show(
          'ActiveState=active Result=success ExecMainCode=0 ExecMainStatus=0',
        );
        await f.launch(layout, { environment });
        const record = await f.waitForRecord(r => r.lastHealthyAt !== null);
        expect(record.problem).toBeNull();
        expect(f.systemctlCalls).toEqual([expectedCall]);
        for (const marker of markers) expect(await f.markerLines(marker)).toEqual([]);
      });

      // A restart pending after exit code 3: failed-to-start, against the image.
      await withFixture(async f => {
        const { image, layout, environment, markers } = await appImage(f);
        f.answers.systemctlShow = show(
          'ActiveState=activating Result=exit-code ExecMainCode=1 ExecMainStatus=3',
        );
        await f.launch(layout, { environment });
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'failed-to-start',
          expectedPath: image,
          exitCode: 3,
          signal: null,
          ranForMs: null,
          lastOutput: [
            "unavailable: the login unit's output is in the systemd journal (journalctl --user -u agent-harbor-background.service)",
          ],
        });
        for (const marker of markers) expect(await f.markerLines(marker)).toEqual([]);
      });

      // Killed by signal 6: SIGABRT.
      await withFixture(async f => {
        const { layout, environment } = await appImage(f);
        f.answers.systemctlShow = show(
          'ActiveState=failed Result=core-dump ExecMainCode=3 ExecMainStatus=6',
        );
        await f.launch(layout, { environment });
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({ exitCode: null, signal: 'SIGABRT' });
      });

      // Exit 0 (already running, or the tray's Quit): healthy.
      await withFixture(async f => {
        const { layout, environment } = await appImage(f);
        f.answers.systemctlShow = show(
          'ActiveState=inactive Result=success ExecMainCode=1 ExecMainStatus=0',
        );
        await f.launch(layout, { environment });
        const record = await f.waitForRecord(r => r.lastHealthyAt !== null);
        expect(record.problem).toBeNull();
      });

      // systemctl does not answer: nothing is recorded, and it is logged.
      await withFixture(async f => {
        const { layout, environment } = await appImage(f);
        f.answers.systemctlShow = null;
        const { status } = await f.launch(layout, { environment });
        await expect.poll(() => f.systemctlCalls.length).toBe(1);
        await status?.whenIdle();
        expect(await f.record()).toBeNull();
        expect(f.warnings.join('\n')).toContain('could not read the login unit');
      });
    });

    test('a script that aborts itself records SIGABRT', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(binary, 'kill -ABRT $$');
        await f.launch(layout);
        // (5)
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'failed-to-start',
          exitCode: null,
          signal: 'SIGABRT',
        });
        expect(await f.markerLines(marker)).toHaveLength(1);
        await expect.poll(() => f.stub.notifications.length).toBe(1);
      });
    });

    test('an exit 1 after the window is exited and the notification names exit code 1', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.cliLayout('linux');
        const marker = await f.script(binary, 'echo "about to fail"\nsleep 0.6\nexit 1');
        const { status } = await f.launch(layout);
        // The start was healthy first: the window ended with the child alive.
        const healthy = await f.waitForRecord(r => r.lastHealthyAt !== null);
        expect(healthy.problem).toBeNull();
        // (6)
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem).toMatchObject({
          state: 'exited',
          exitCode: 1,
          signal: null,
          consecutiveFailures: 1,
          lastOutput: ['about to fail'],
        });
        expect(record.problem!.ranForMs).toBeGreaterThanOrEqual(STARTUP_WINDOW_MS);
        expect(await f.markerLines(marker)).toHaveLength(1);
        await status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(1);
        expect(f.stub.notifications[0]).toMatchObject({
          title: TITLES.exited,
          body: 'It exited unexpectedly (exit code 1), so the tray icon, the launcher shortcuts and voice entry are unavailable until you quit and reopen Agent Harbor. Details: Help → Background Process Status.',
        });
      });
    });

    test('an exit 0 at once records no problem and does not notify', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(binary, 'echo "already running (instance lock)" >&2\nexit 0');
        const { status } = await f.launch(layout);
        // (7)
        const record = await f.waitForRecord(r => r.lastHealthyAt !== null);
        expect(record.problem).toBeNull();
        expect(await f.markerLines(marker)).toHaveLength(1);
        await sleep(STARTUP_WINDOW_MS * 2);
        await status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(0);
        expect((await f.record())!.problem).toBeNull();
      });
    });

    test('a later healthy start clears a recorded problem', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        await f.script(binary, 'exit 3');
        await f.launch(layout);
        await f.waitForRecord(r => r.problem?.state === 'failed-to-start');

        // (8) The next launch's child is alive when the window ends.
        const marker = await f.script(binary, 'sleep 1\nexit 0');
        const { status } = await f.launch(layout);
        const record = await f.waitForRecord(r => r.problem === null);
        expect(record.lastHealthyAt).not.toBeNull();
        expect(await f.markerLines(marker)).toHaveLength(1);
        await status!.showDialog();
        expect(lastDialog(f.stub).message).toBe('No Background Process problem recorded.');
        expect(lastDialog(f.stub).detail).toBe(`Last healthy start: ${record.lastHealthyAt}.`);
        expect(f.stub.notifications).toHaveLength(1);
      });
    });

    test('an exit after before-quit records nothing', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(binary, 'sleep 0.1\nexit 3');
        const { status } = await f.launch(layout);
        // (9)
        f.stub.app.emit('before-quit');
        await expect.poll(() => f.markerLines(marker)).toHaveLength(1);
        await expect.poll(() => f.spawned[0].exitCode).toBe(3);
        await sleep(STARTUP_WINDOW_MS * 2);
        await status!.whenIdle();
        expect(await f.record()).toBeNull();
        expect(f.stub.notifications).toHaveLength(0);
      });
    });

    test('negative control: a present, healthy binary gives no notification', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const marker = await f.script(binary, 'sleep 0.5\nexit 0');
        const { status } = await f.launch(layout);
        const record = await f.waitForRecord(r => r.lastHealthyAt !== null);
        expect(record.problem).toBeNull();
        expect(record.notified).toEqual([]);
        expect(await f.markerLines(marker)).toHaveLength(1);
        await expect.poll(() => f.spawned[0].exitCode, { timeout: 5_000 }).toBe(0);
        await status!.whenIdle();
        expect(f.stub.notifications).toHaveLength(0);
        expect((await f.record())!.problem).toBeNull();
        // The child was spawned detached, with its output going to the log.
        expect(f.spawned[0].spawnargs).toEqual([binary]);
      });
    });

    test('the log is rotated at 1 MiB and each failure reads only its own output', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        const logPath = join(f.userData, 'logs', 'ah-background.log');
        await mkdir(join(f.userData, 'logs'), { recursive: true });
        await writeFile(logPath, `${'x'.repeat(1024 * 1024 - 1)}\nold line\n`);
        await f.script(binary, 'echo "first run"\nexit 2');
        await f.launch(layout);
        let record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem!.lastOutput).toEqual(['first run']);
        expect((await readFile(`${logPath}.1`, 'utf8')).endsWith('old line\n')).toBe(true);
        expect(await readFile(logPath, 'utf8')).toBe('first run\n');

        // A second spawn appends; its last output starts after the first's.
        await f.script(binary, 'echo "second run"\nexit 2');
        await f.launch(layout);
        record = await f.waitForRecord(r => r.problem?.consecutiveFailures === 2);
        expect(record.problem!.lastOutput).toEqual(['second run']);
        expect(await readFile(logPath, 'utf8')).toBe('first run\nsecond run\n');
      });
    });

    test('long lines are cut to 500 characters', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        await f.script(binary, `printf '%0700d\\n' 0\nexit 4`);
        await f.launch(layout);
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem!.lastOutput).toEqual(['0'.repeat(500)]);
      });
    });

    test('a log that cannot be opened leaves the output unavailable', async () => {
      await withFixture(async f => {
        const { layout, binary } = await f.macLayout();
        // `logs` is a file, so the log directory cannot be created.
        await mkdir(f.userData, { recursive: true });
        await writeFile(join(f.userData, 'logs'), 'not a directory');
        const marker = await f.script(binary, 'echo "lost"\nexit 5');
        await f.launch(layout);
        const record = await f.waitForRecord(r => r.problem !== null);
        expect(record.problem!.exitCode).toBe(5);
        expect(record.problem!.lastOutput).toHaveLength(1);
        expect(record.problem!.lastOutput[0]).toMatch(/^unavailable: /);
        expect(await f.markerLines(marker)).toHaveLength(1);
      });
    });
  });
});
