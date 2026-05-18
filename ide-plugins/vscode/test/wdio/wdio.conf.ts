/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { spawnSync, type ChildProcessWithoutNullStreams } from 'node:child_process';
import fsSync, { type Dirent } from 'node:fs';
import fs from 'node:fs/promises';
import { createRequire } from 'node:module';
import os from 'node:os';
import path from 'node:path';

import type { Options } from '@wdio/types';

import { readWebuiPid, startRealDaemon, stopDaemonPid } from './helpers/daemon';

const extensionRoot = path.resolve(__dirname, '..', '..');
const requireFromConfig = createRequire(__filename);
const repoRoot = path.resolve(extensionRoot, '..', '..');
const repoWdioRoot = path.join(repoRoot, '.tmp', 'wd');
const defaultTmpRoot =
  process.platform === 'win32'
    ? path.join(os.tmpdir(), 'ah-wdio-vscode')
    : isNixOS()
      ? path.join(repoWdioRoot, 'r')
      : '/tmp/ah-wdio-vscode';
const tmpRoot = path.resolve(process.env['AH_VSCODE_E2E_TMPDIR'] ?? defaultTmpRoot);
const vscodeCachePath = path.resolve(
  process.env['AH_VSCODE_E2E_CACHE_DIR'] ??
    (isNixOS() ? path.join(repoWdioRoot, 'c') : path.join(tmpRoot, 'vscode-cache')),
);
const steamRunWrapperRoot = isNixOS() ? path.join(repoWdioRoot, 'w') : tmpRoot;
const vscodeStoragePath = path.join(
  tmpRoot,
  `storage-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2)}`,
);
fsSync.mkdirSync(tmpRoot, { recursive: true });
fsSync.mkdirSync(vscodeCachePath, { recursive: true });
fsSync.mkdirSync(steamRunWrapperRoot, { recursive: true });
fsSync.mkdirSync(vscodeStoragePath, { recursive: true });
process.env['TMPDIR'] = tmpRoot;
process.env['TEMP'] = tmpRoot;
process.env['TMP'] = tmpRoot;

let harnessChild: ChildProcessWithoutNullStreams | undefined;
let harnessRoot: string | undefined;

interface VSCodeRuntime {
  binary?: string;
  version: string;
}

interface CachedVSCodeCandidate {
  binary: string;
  version: string;
  sortVersion: [number, number, number];
}

interface InferredBinaryVersion {
  concreteVersion?: string;
  serviceVersion: string;
}

interface HarnessPaths {
  mode: 'activation' | 'auto-start';
  root: string;
  artifactDir: string;
  daemonPidFilePath: string;
  daemonControlSockPath: string;
  webuiPidFilePath: string;
  wrapper?: string;
}

function readJsonObject(filePath: string): Record<string, unknown> | undefined {
  try {
    const parsed = JSON.parse(fsSync.readFileSync(filePath, 'utf8')) as unknown;
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed)
      ? (parsed as Record<string, unknown>)
      : undefined;
  } catch {
    return undefined;
  }
}

function stringValue(record: Record<string, unknown> | undefined, key: string): string | undefined {
  const value = record?.[key];
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

function parseVersionParts(version: string): [number, number, number] | undefined {
  const match = /^(\d+)\.(\d+)\.(\d+)/.exec(version);
  if (!match) {
    return undefined;
  }
  const [, major, minor, patch] = match;
  if (major === undefined || minor === undefined || patch === undefined) {
    return undefined;
  }
  return [Number(major), Number(minor), Number(patch)];
}

function compareVersionParts(
  left: [number, number, number],
  right: [number, number, number],
): number {
  for (const index of [0, 1, 2] as const) {
    const diff = left[index] - right[index];
    if (diff !== 0) {
      return diff;
    }
  }
  return 0;
}

function shellSingleQuote(value: string): string {
  return `'${value.replace(/'/g, "'\\''")}'`;
}

function isNixOS(): boolean {
  return process.platform === 'linux' && fsSync.existsSync('/etc/NIXOS');
}

function needsSteamRun(binary: string): boolean {
  if (!isNixOS()) {
    return false;
  }

  const resolved = (() => {
    try {
      return fsSync.realpathSync(binary);
    } catch {
      return binary;
    }
  })();
  return !resolved.startsWith('/nix/store/');
}

function visibleInsideSteamRun(binary: string): boolean {
  const resolved = (() => {
    try {
      return fsSync.realpathSync(binary);
    } catch {
      return binary;
    }
  })();
  return resolved !== '/tmp' && !resolved.startsWith('/tmp/');
}

function steamRunWrapperFor(binary: string, label: string): string {
  if (!needsSteamRun(binary)) {
    return binary;
  }

  if (!visibleInsideSteamRun(binary)) {
    throw new Error(
      `Cannot run ${binary} through steam-run because steam-run replaces /tmp; set AH_VSCODE_E2E_CACHE_DIR to a non-/tmp path or use a Nix-provided VS Code binary.`,
    );
  }

  const steamRun = executableOnPath('steam-run');
  if (steamRun === undefined) {
    return binary;
  }

  const safeLabel = label.replace(/[^A-Za-z0-9_.-]/g, '-');
  const wrapperPath = path.join(steamRunWrapperRoot, `${safeLabel}-steam-run.sh`);
  fsSync.writeFileSync(
    wrapperPath,
    `#!/usr/bin/env bash
exec ${shellSingleQuote(steamRun)} ${shellSingleQuote(binary)} "$@"
`,
    { mode: 0o755 },
  );
  fsSync.chmodSync(wrapperPath, 0o755);
  return wrapperPath;
}

function extensionMinimumVSCodeVersion(): [number, number, number] | undefined {
  const packageJson = readJsonObject(path.join(extensionRoot, 'package.json'));
  const engines = packageJson?.['engines'];
  if (!engines || typeof engines !== 'object' || Array.isArray(engines)) {
    return undefined;
  }

  const vscodeRange = stringValue(engines as Record<string, unknown>, 'vscode');
  const minimum = vscodeRange ? /(\d+\.\d+\.\d+)/.exec(vscodeRange)?.[1] : undefined;
  return minimum ? parseVersionParts(minimum) : undefined;
}

function satisfiesExtensionEngine(version: string): boolean {
  const minimum = extensionMinimumVSCodeVersion();
  const candidate = parseVersionParts(version);
  return (
    minimum === undefined || candidate === undefined || compareVersionParts(candidate, minimum) >= 0
  );
}

function vscodeDownloadPlatform(): string {
  if (process.platform === 'darwin') {
    return process.arch === 'arm64' ? 'darwin-arm64' : 'darwin';
  }
  if (process.platform === 'win32') {
    return process.arch === 'arm64' ? 'win32-arm64-archive' : 'win32-x64-archive';
  }
  if (process.arch === 'arm64') {
    return 'linux-arm64';
  }
  if (process.arch === 'arm') {
    return 'linux-armhf';
  }
  return 'linux-x64';
}

function vscodeExecutablePath(bundlePath: string, insiders: boolean): string {
  if (process.platform === 'darwin') {
    const appName = insiders ? 'Visual Studio Code - Insiders.app' : 'Visual Studio Code.app';
    return path.join(bundlePath, appName, 'Contents', 'MacOS', 'Electron');
  }
  if (process.platform === 'win32') {
    return path.join(bundlePath, insiders ? 'Code - Insiders.exe' : 'Code.exe');
  }
  return path.join(bundlePath, insiders ? 'code-insiders' : 'code');
}

function vscodeAppRootCandidates(bundlePath: string, insiders: boolean): string[] {
  const roots = [path.join(bundlePath, 'resources', 'app')];
  if (process.platform === 'darwin') {
    const appName = insiders ? 'Visual Studio Code - Insiders.app' : 'Visual Studio Code.app';
    roots.push(path.join(bundlePath, appName, 'Contents', 'Resources', 'app'));
  }
  return roots;
}

function cachedVSCodeRuntime(): VSCodeRuntime | undefined {
  const platform = vscodeDownloadPlatform();
  const candidates: CachedVSCodeCandidate[] = [];

  let entries: Dirent[];
  try {
    entries = fsSync.readdirSync(vscodeCachePath, { withFileTypes: true });
  } catch {
    return undefined;
  }

  for (const entry of entries) {
    if (!entry.isDirectory() || !entry.name.startsWith(`vscode-${platform}-`)) {
      continue;
    }

    const bundlePath = path.join(vscodeCachePath, entry.name);
    if (!fsSync.existsSync(path.join(bundlePath, 'is-complete'))) {
      continue;
    }

    const appRoots = vscodeAppRootCandidates(bundlePath, entry.name.includes('insiders'));
    const appRoot = appRoots.find(candidate =>
      fsSync.existsSync(path.join(candidate, 'package.json')),
    );
    if (appRoot === undefined) {
      continue;
    }

    const productJson = readJsonObject(path.join(appRoot, 'product.json'));
    const packageJson = readJsonObject(path.join(appRoot, 'package.json'));
    const productVersion = stringValue(productJson, 'version');
    const packageVersion = stringValue(packageJson, 'version');
    const concreteVersion = productVersion ?? packageVersion;
    if (concreteVersion === undefined || !satisfiesExtensionEngine(concreteVersion)) {
      continue;
    }

    const insiders =
      stringValue(productJson, 'quality') === 'insider' || concreteVersion.includes('insider');
    const binary = vscodeExecutablePath(bundlePath, insiders);
    if (!fsSync.existsSync(binary)) {
      continue;
    }

    candidates.push({
      binary: steamRunWrapperFor(binary, `cached-${entry.name}`),
      version: insiders ? 'insiders' : concreteVersion,
      sortVersion: parseVersionParts(concreteVersion) ?? [0, 0, 0],
    });
  }

  candidates.sort((left, right) => compareVersionParts(right.sortVersion, left.sortVersion));
  const selected = candidates[0];
  return selected ? { binary: selected.binary, version: selected.version } : undefined;
}

function executableOnPath(name: string): string | undefined {
  const pathEnv = process.env['PATH'] ?? '';
  const suffixes = process.platform === 'win32' ? ['.cmd', '.exe', ''] : [''];
  for (const dir of pathEnv.split(path.delimiter)) {
    for (const suffix of suffixes) {
      const candidate = path.join(dir, `${name}${suffix}`);
      try {
        fsSync.accessSync(candidate, fsSync.constants.X_OK);
        return candidate;
      } catch {
        // Keep looking through PATH.
      }
    }
  }
  return undefined;
}

function executableFile(candidate: string | undefined): string | undefined {
  if (candidate === undefined || candidate.length === 0) {
    return undefined;
  }

  try {
    fsSync.accessSync(candidate, fsSync.constants.X_OK);
    return candidate;
  } catch {
    return undefined;
  }
}

function npmChromedriverBinary(): string | undefined {
  try {
    const chromedriver = requireFromConfig('chromedriver') as { path?: unknown };
    return executableFile(typeof chromedriver.path === 'string' ? chromedriver.path : undefined);
  } catch {
    return undefined;
  }
}

function resolveChromedriverBinary(): string | undefined {
  const envBinary =
    executableFile(process.env['CHROMEDRIVER_PATH']) ??
    executableFile(process.env['CHROMEDRIVER_FILEPATH']);
  if (envBinary !== undefined) {
    return envBinary;
  }

  const pathBinary = executableOnPath('chromedriver');
  if (pathBinary !== undefined) {
    return pathBinary;
  }

  const repoSteamRunWrapper = executableFile(
    path.resolve(repoRoot, '.tmp', 't', 'chromedriver-142-steam-run.sh'),
  );
  return repoSteamRunWrapper ?? npmChromedriverBinary();
}

const chromedriverBinary = resolveChromedriverBinary();

function inferBinaryVersion(binary: string): InferredBinaryVersion | undefined {
  const result = spawnSync(binary, ['--version'], {
    encoding: 'utf8',
    timeout: 5000,
  });
  const firstLine = result.stdout
    .split(/\r?\n/)
    .find(line => line.trim().length > 0)
    ?.trim();
  if (firstLine !== undefined) {
    return {
      concreteVersion: firstLine,
      serviceVersion: firstLine.includes('insider') ? 'insiders' : firstLine,
    };
  }

  const basename = path.basename(binary).toLowerCase();
  return basename.includes('insiders') ? { serviceVersion: 'insiders' } : undefined;
}

function localVSCodeRuntime(): VSCodeRuntime | undefined {
  for (const command of ['code-insiders', 'code']) {
    const binary = executableOnPath(command);
    if (binary === undefined) {
      continue;
    }
    const inferredVersion = inferBinaryVersion(binary);
    if (inferredVersion === undefined) {
      continue;
    }
    if (inferredVersion.concreteVersion === undefined) {
      continue;
    }
    if (!satisfiesExtensionEngine(inferredVersion.concreteVersion)) {
      continue;
    }
    return { binary, version: inferredVersion.serviceVersion };
  }
  return undefined;
}

function resolveVSCodeRuntime(): VSCodeRuntime {
  const requestedVersion = process.env['AH_VSCODE_E2E_BROWSER_VERSION'];
  const requestedBinary = process.env['AH_VSCODE_E2E_BINARY'];
  if (requestedBinary) {
    return {
      binary: steamRunWrapperFor(requestedBinary, 'requested-vscode'),
      version:
        requestedVersion ?? inferBinaryVersion(requestedBinary)?.serviceVersion ?? 'insiders',
    };
  }

  return (
    cachedVSCodeRuntime() ??
    localVSCodeRuntime() ?? {
      version: requestedVersion ?? 'insiders',
    }
  );
}

const vscodeRuntime = resolveVSCodeRuntime();

function modeForSpecs(specs: string[]): 'activation' | 'auto-start' {
  return specs.some(spec => spec.includes('daemon-discovery.e2e.ts')) ? 'auto-start' : 'activation';
}

function surfaceForSpecs(specs: string[]): 'webview' | 'both' {
  return specs.some(spec => spec.includes('chat-sessions.e2e.ts')) ? 'both' : 'webview';
}

function specPathIncludes(spec: string, suffix: string): boolean {
  return spec.split(path.sep).join('/').includes(suffix);
}

function workspaceModeForSpecs(
  specs: string[],
):
  | 'window-per-task'
  | 'multi-root-worktrees'
  | 'protocol-branch-workspace'
  | 'single-window-live-retarget' {
  if (specs.some(spec => specPathIncludes(spec, 'workspace/window-per-task.e2e.ts'))) {
    return 'window-per-task';
  }
  if (specs.some(spec => specPathIncludes(spec, 'workspace/live-retarget.e2e.ts'))) {
    return 'single-window-live-retarget';
  }
  if (specs.some(spec => specPathIncludes(spec, 'workspace/protocol-branch-workspace.e2e.ts'))) {
    return 'protocol-branch-workspace';
  }
  return 'multi-root-worktrees';
}

function proposedApiArgsForSpecs(specs: string[]): Record<string, string> | undefined {
  return specs.some(spec => spec.includes('chat-sessions.e2e.ts'))
    ? { 'enable-proposed-api': 'agent-harbor.agent-harbor-vscode-extension' }
    : undefined;
}

function verboseVSCodeLogging(): boolean {
  return process.env['AH_VSCODE_E2E_VERBOSE_LOGGING'] === '1';
}

function vscodeArgsForSpecs(specs: string[]): Record<string, string | boolean> {
  return {
    'disable-telemetry': true,
    'disable-extensions': false,
    'no-zygote': true,
    'disable-gpu': true,
    'disable-gpu-compositing': true,
    'disable-dev-shm-usage': true,
    ...(proposedApiArgsForSpecs(specs) ?? {}),
  };
}

function vscodeProxyOptionsForSpecs(): { connectionTimeout: number; commandTimeout: number } {
  return {
    connectionTimeout: 60_000,
    commandTimeout: 60_000,
  };
}

function requestedSpecsFromArgv(argv: string[]): string[] {
  const specs: string[] = [];
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    const nextArg = argv[index + 1];
    if (arg === '--spec' && nextArg) {
      specs.push(...nextArg.split(','));
      index += 1;
    } else if (arg?.startsWith('--spec=')) {
      specs.push(...arg.slice('--spec='.length).split(','));
    }
  }
  return specs.filter(spec => spec.length > 0);
}

function createAhWrapperSync(root: string, realAh: string): string {
  const wrapperPath = path.join(
    root,
    process.platform === 'win32' ? 'ah-wrapper.cmd' : 'ah-wrapper.sh',
  );
  const evidencePath = path.join(root, 'ah-wrapper-evidence.json');
  process.env['AH_VSCODE_E2E_WRAPPER_EVIDENCE'] = evidencePath;

  if (process.platform === 'win32') {
    fsSync.writeFileSync(
      wrapperPath,
      `@echo off\r\nsetlocal enabledelayedexpansion\r\necho {"pid":%PROCESSID%} > "%AH_VSCODE_E2E_WRAPPER_EVIDENCE%"\r\n"${realAh}" %*\r\n`,
    );
  } else {
    fsSync.writeFileSync(
      wrapperPath,
      `#!/usr/bin/env bash
set -euo pipefail
printf '{"pid":%s,"args":[' "$$" > "$AH_VSCODE_E2E_WRAPPER_EVIDENCE"
first=1
next=()
for arg in "$@"; do
  if [ "$arg" = "--background" ]; then
    continue
  fi
  if [ "$first" = 0 ]; then printf ',' >> "$AH_VSCODE_E2E_WRAPPER_EVIDENCE"; fi
  first=0
  printf '%s' "$arg" | node -e 'process.stdin.on("data", d => process.stdout.write(JSON.stringify(d.toString())))' >> "$AH_VSCODE_E2E_WRAPPER_EVIDENCE"
  next+=("$arg")
done
printf ']}' >> "$AH_VSCODE_E2E_WRAPPER_EVIDENCE"
exec "${realAh}" "\${next[@]}"
`,
      { mode: 0o755 },
    );
    fsSync.chmodSync(wrapperPath, 0o755);
  }

  return wrapperPath;
}

function prepareHarnessPaths(mode: 'activation' | 'auto-start'): HarnessPaths {
  const existingRoot = process.env['AH_VSCODE_E2E_HARNESS_ROOT'];
  const existingMode = process.env['AH_VSCODE_E2E_MODE'];
  if (existingRoot && (existingMode === 'activation' || existingMode === 'auto-start')) {
    if (existingMode !== mode) {
      throw new Error(
        `WDIO harness was prepared for ${existingMode}, but ${mode} specs were requested`,
      );
    }
    const existingPaths: HarnessPaths = {
      mode: existingMode,
      root: existingRoot,
      artifactDir:
        process.env['AH_VSCODE_E2E_ARTIFACT_DIR'] ?? path.join(existingRoot, 'artifacts'),
      daemonPidFilePath: process.env['AH_DAEMON_PID_FILE'] ?? path.join(existingRoot, 'daemon.pid'),
      daemonControlSockPath:
        process.env['AH_DAEMON_CONTROL_SOCK'] ?? path.join(existingRoot, 'daemon.sock'),
      webuiPidFilePath: process.env['AH_WEBUI_PID_FILE'] ?? path.join(existingRoot, 'webui.pid'),
    };
    const wrapper = process.env['AH_VSCODE_E2E_AH_WRAPPER'];
    if (wrapper !== undefined) {
      existingPaths.wrapper = wrapper;
    }
    return existingPaths;
  }

  const root = fsSync.mkdtempSync(path.join(tmpRoot, `harness-${mode}-`));
  const artifactDir = path.join(extensionRoot, 'test-results', 'wdio', path.basename(root));
  const daemonPidFilePath = path.join(root, 'daemon.pid');
  const daemonControlSockPath = path.join(root, 'daemon.sock');
  const webuiPidFilePath = path.join(root, 'webui.pid');
  fsSync.mkdirSync(artifactDir, { recursive: true });

  process.env['AH_VSCODE_E2E_HARNESS_ROOT'] = root;
  process.env['AH_VSCODE_E2E_ARTIFACT_DIR'] = artifactDir;
  process.env['AH_VSCODE_E2E_MODE'] = mode;
  process.env['AH_DAEMON_PID_FILE'] = daemonPidFilePath;
  process.env['AH_DAEMON_CONTROL_SOCK'] = daemonControlSockPath;
  process.env['AH_WEBUI_PID_FILE'] = webuiPidFilePath;

  if (mode === 'auto-start') {
    const realAh =
      process.env['AH_VSCODE_E2E_AH_BIN'] ??
      path.resolve(extensionRoot, '..', '..', 'target', 'debug', 'ah');
    fsSync.accessSync(realAh, fsSync.constants.X_OK);
    const wrapper = createAhWrapperSync(root, realAh);
    process.env['AH_VSCODE_E2E_AH_WRAPPER'] = wrapper;
    return {
      mode,
      root,
      artifactDir,
      daemonPidFilePath,
      daemonControlSockPath,
      webuiPidFilePath,
      wrapper,
    };
  }

  return {
    mode,
    root,
    artifactDir,
    daemonPidFilePath,
    daemonControlSockPath,
    webuiPidFilePath,
  };
}

const requestedSpecs = requestedSpecsFromArgv(process.argv);
const harnessPaths = prepareHarnessPaths(modeForSpecs(requestedSpecs));
harnessRoot = harnessPaths.root;
const originalLoopDriverScript = process.env['AH_LOOP_DRIVER_SCRIPT'];

function resolveLoopDriverScript(): string {
  const configured = process.env['AH_LOOP_DRIVER_SCRIPT'];
  if (configured) {
    fsSync.accessSync(configured, fsSync.constants.R_OK);
    return configured;
  }

  const candidate = path.resolve(
    extensionRoot,
    '..',
    '..',
    'packages',
    'loop-driver',
    'dist',
    'cli.js',
  );
  fsSync.accessSync(candidate, fsSync.constants.R_OK);
  process.env['AH_LOOP_DRIVER_SCRIPT'] = candidate;
  return candidate;
}

export const config: Options.Testrunner = {
  runner: 'local',
  specs: ['./specs/smoke/**/*.e2e.ts'],
  maxInstances: 1,
  logLevel: (process.env['AH_VSCODE_E2E_WDIO_LOG_LEVEL'] ?? 'warn') as NonNullable<
    Options.Testrunner['logLevel']
  >,
  framework: 'mocha',
  reporters: ['spec'],
  mochaOpts: {
    ui: 'bdd',
    timeout: 300_000,
  },
  capabilities: [
    {
      browserName: 'vscode',
      browserVersion: vscodeRuntime.version,
      'wdio:enforceWebDriverClassic': true,
      ...(chromedriverBinary ? { 'wdio:chromedriverOptions': { binary: chromedriverBinary } } : {}),
      'wdio:vscodeOptions': {
        version: vscodeRuntime.version,
        extensionPath: extensionRoot,
        workspacePath: harnessPaths.root,
        storagePath: vscodeStoragePath,
        ...(vscodeRuntime.binary ? { binary: vscodeRuntime.binary } : {}),
        vscodeProxyOptions: vscodeProxyOptionsForSpecs(),
        verboseLogging: verboseVSCodeLogging(),
        vscodeArgs: vscodeArgsForSpecs(requestedSpecs),
        userSettings: {
          'agentHarbor.autoStartDaemon': harnessPaths.mode === 'auto-start',
          'agentHarbor.ahPath': harnessPaths.wrapper ?? process.env['AH_VSCODE_E2E_AH_BIN'] ?? 'ah',
          'agentHarbor.pidFilePath': harnessPaths.webuiPidFilePath,
          'agentHarbor.probeIntervalMs': 250,
          'agentHarbor.sidebar.surface': surfaceForSpecs(requestedSpecs),
          'agentHarbor.workspaceMode': workspaceModeForSpecs(requestedSpecs),
        },
      },
    } as unknown as WebdriverIO.Capabilities,
  ],
  services: [['vscode', { cachePath: vscodeCachePath }]],

  beforeSession: async (_config, capabilities, specs) => {
    const mode = modeForSpecs(specs);
    if (mode !== harnessPaths.mode) {
      throw new Error(
        `WDIO harness was prepared for ${harnessPaths.mode}, but ${mode} specs were requested`,
      );
    }

    const vscodeOptions = (capabilities as Record<string, unknown>)['wdio:vscodeOptions'] as {
      userSettings: Record<string, unknown>;
      vscodeArgs?: Record<string, string | boolean>;
      vscodeProxyOptions?: { connectionTimeout: number; commandTimeout: number };
      binary?: string;
    };

    if (vscodeRuntime.binary) {
      vscodeOptions.binary = vscodeRuntime.binary;
    }
    vscodeOptions.userSettings['agentHarbor.sidebar.surface'] = surfaceForSpecs(specs);
    vscodeOptions.userSettings['agentHarbor.workspaceMode'] = workspaceModeForSpecs(specs);
    vscodeOptions.vscodeArgs = vscodeArgsForSpecs(specs);
    vscodeOptions.vscodeProxyOptions = vscodeProxyOptionsForSpecs();

    if (mode === 'activation') {
      resolveLoopDriverScript();
      if (specs.some(spec => spec.endsWith(path.join('ui', 'voice.e2e.ts')))) {
        process.env['AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT'] = 'Approved from VS Code voice input';
      }
      const harness = await startRealDaemon(harnessPaths.root, harnessPaths.webuiPidFilePath);
      harnessChild = harness.child;
      process.env['AH_VSCODE_E2E_DAEMON_PID'] = harness.webuiPid.pid.toString();
      process.env['AH_VSCODE_E2E_BASE_URL'] = harness.baseUrl;
    }
  },

  afterSession: async () => {
    if (harnessChild?.pid) {
      await stopDaemonPid(harnessChild.pid);
      harnessChild = undefined;
    }
    if (harnessPaths.mode === 'auto-start') {
      try {
        const webuiPid = await readWebuiPid(harnessPaths.webuiPidFilePath);
        await stopDaemonPid(webuiPid.pid);
      } catch {
        // The smoke may fail before auto-start creates the pid file.
      }
    }
    if (harnessRoot) {
      await fs.rm(harnessRoot, { recursive: true, force: true });
      harnessRoot = undefined;
    }
    delete process.env['AH_VSCODE_E2E_ARTIFACT_DIR'];
    delete process.env['AH_VSCODE_E2E_MODE'];
    delete process.env['AH_VSCODE_E2E_HARNESS_ROOT'];
    delete process.env['AH_VSCODE_E2E_DAEMON_PID'];
    delete process.env['AH_VSCODE_E2E_BASE_URL'];
    delete process.env['AH_VSCODE_E2E_AH_WRAPPER'];
    delete process.env['AH_VSCODE_E2E_WRAPPER_EVIDENCE'];
    delete process.env['AH_DAEMON_PID_FILE'];
    delete process.env['AH_DAEMON_CONTROL_SOCK'];
    delete process.env['AH_WEBUI_PID_FILE'];
    if (originalLoopDriverScript === undefined) {
      delete process.env['AH_LOOP_DRIVER_SCRIPT'];
    } else {
      process.env['AH_LOOP_DRIVER_SCRIPT'] = originalLoopDriverScript;
    }
  },
};
