/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Tests for the automation-mode parent-link supervision (`automation-stdio.ts`).
 *
 * The integration tests at the bottom run a real child Node process with real
 * OS pipes: the parent closes its end of the child's stdin and stdout, exactly
 * what happens when `ah` is SIGKILLed, and the child must exit on its own
 * instead of dying on (or, under Electron, hanging behind a dialog for) an
 * uncaught asynchronous `EPIPE`. A control case runs the same child without
 * the link to pin down the failure mechanism.
 *
 * Mock justification: the unit tests use `EventEmitter`-based fake streams and
 * an injected parent-pid accessor, because the conditions under test (a
 * stream emitting `EPIPE`, the parent pid changing or vanishing) cannot be
 * produced deterministically on the test runner's own stdio or parent without
 * killing the runner. The behaviour against real pipes is covered by the
 * child-process tests.
 */

import { test, expect } from '@playwright/test';
import { spawn } from 'child_process';
import { build } from 'esbuild';
import { EventEmitter } from 'events';
import { mkdtemp, readFile, rm, writeFile } from 'fs/promises';
import { tmpdir } from 'os';
import { join } from 'path';
import {
  AUTOMATION_UNCAUGHT_EXCEPTION_EXIT_CODE,
  AutomationStdioLink,
  armShutdownDeadline,
  installAutomationCrashHandlers,
  isBrokenPipeError,
  type CrashHandlerProcess,
  type StdioStream,
} from '../automation-stdio';

class FakeStream extends EventEmitter implements StdioStream {
  readonly chunks: string[] = [];
  throwOnWrite: Error | null = null;

  write(chunk: string): boolean {
    if (this.throwOnWrite) {
      throw this.throwOnWrite;
    }
    this.chunks.push(chunk);
    return true;
  }
}

function pipeError(code: string): NodeJS.ErrnoException {
  const error = new Error(`write ${code}`) as NodeJS.ErrnoException;
  error.code = code;
  return error;
}

function makeLink(overrides: { ppid?: () => number; alive?: (pid: number) => boolean } = {}) {
  const stdout = new FakeStream();
  const stderr = new FakeStream();
  const link = new AutomationStdioLink({
    stdout: () => stdout,
    stderr: () => stderr,
    getParentPid: overrides.ppid ?? (() => 4242),
    isProcessAlive: overrides.alive ?? (() => true),
    // Ticks are driven explicitly through checkParent().
    watchdogIntervalMs: 60_000,
  });
  return { link, stdout, stderr };
}

test.describe('isBrokenPipeError', () => {
  test('recognises broken-pipe codes only', () => {
    for (const code of ['EPIPE', 'ECONNRESET', 'EOF', 'ERR_STREAM_DESTROYED']) {
      expect(isBrokenPipeError(pipeError(code)), code).toBe(true);
    }
    expect(isBrokenPipeError(pipeError('ENOENT'))).toBe(false);
    expect(isBrokenPipeError(new Error('plain'))).toBe(false);
    expect(isBrokenPipeError(null)).toBe(false);
    expect(isBrokenPipeError('EPIPE')).toBe(false);
  });
});

test.describe('AutomationStdioLink', () => {
  test('writes protocol lines while the parent is alive', () => {
    const { link, stdout } = makeLink();
    expect(link.writeLine('{"a":1}')).toBe(true);
    expect(stdout.chunks).toEqual(['{"a":1}\n']);
    expect(link.isParentGone()).toBe(false);
  });

  test('an EPIPE error event marks the parent gone once and drops later writes', () => {
    const { link, stdout } = makeLink();
    const reasons: string[] = [];
    link.onParentGone(reason => reasons.push(reason));
    link.attach();

    // Without the link's listener this emit would throw (unhandled 'error').
    stdout.emit('error', pipeError('EPIPE'));
    stdout.emit('error', pipeError('ERR_STREAM_DESTROYED'));

    expect(reasons).toEqual(['stdout pipe closed (EPIPE)']);
    expect(link.isParentGone()).toBe(true);
    expect(link.writeLine('{"method":"shutdown"}')).toBe(false);
    expect(stdout.chunks).toEqual([]);
    link.detach();
  });

  test('a broken stderr also counts and silences diagnostics', () => {
    const { link, stderr } = makeLink();
    link.attach();
    stderr.emit('error', pipeError('EPIPE'));
    expect(link.parentGoneReason).toBe('stderr pipe closed (EPIPE)');
    expect(link.writeDiagnostic('late')).toBe(false);
    link.detach();
  });

  test('a synchronous broken-pipe throw is absorbed', () => {
    const { link, stdout } = makeLink();
    stdout.throwOnWrite = pipeError('EPIPE');
    expect(link.writeLine('x')).toBe(false);
    expect(link.isParentGone()).toBe(true);
  });

  test('a synchronous non-pipe throw propagates', () => {
    const { link, stdout } = makeLink();
    stdout.throwOnWrite = new TypeError('bad chunk');
    expect(() => link.writeLine('x')).toThrow('bad chunk');
    expect(link.isParentGone()).toBe(false);
  });

  test('late subscribers are told asynchronously', async () => {
    const { link } = makeLink();
    link.markParentGone('stdin closed');
    const reason = await new Promise<string>(resolve => link.onParentGone(resolve));
    expect(reason).toBe('stdin closed');
  });

  test('unsubscribed listeners are not called and a throwing listener does not stop others', () => {
    const { link } = makeLink();
    const calls: string[] = [];
    const unsubscribe = link.onParentGone(() => calls.push('removed'));
    link.onParentGone(() => {
      throw new Error('listener boom');
    });
    link.onParentGone(() => calls.push('kept'));
    unsubscribe();
    link.markParentGone('x');
    expect(calls).toEqual(['kept']);
  });

  test('watchdog detects re-parenting', () => {
    let ppid = 4242;
    const { link } = makeLink({ ppid: () => ppid });
    link.attach();
    link.checkParent();
    expect(link.isParentGone()).toBe(false);
    ppid = 1;
    link.checkParent();
    expect(link.parentGoneReason).toBe('parent pid 4242 exited (re-parented to 1)');
    link.detach();
  });

  test('watchdog detects a vanished parent pid without re-parenting (Windows)', () => {
    let alive = true;
    const { link } = makeLink({ alive: () => alive });
    link.attach();
    alive = false;
    link.checkParent();
    expect(link.parentGoneReason).toBe('parent pid 4242 no longer exists');
    link.detach();
  });

  test('watchdog stays off when started by init', () => {
    const { link } = makeLink({ ppid: () => 1, alive: () => false });
    link.attach();
    link.checkParent();
    expect(link.isParentGone()).toBe(false);
    link.detach();
  });
});

class FakeProcess extends EventEmitter implements CrashHandlerProcess {}

test.describe('installAutomationCrashHandlers', () => {
  test('routes uncaught broken pipes to the link without exiting', () => {
    const { link } = makeLink();
    const proc = new FakeProcess();
    const exits: number[] = [];
    installAutomationCrashHandlers({ link, exit: code => exits.push(code), proc });

    proc.emit('uncaughtException', pipeError('EPIPE'), 'uncaughtException');

    expect(link.isParentGone()).toBe(true);
    expect(exits).toEqual([]);
  });

  test('logs other uncaught exceptions to stderr and the log file, then exits non-zero', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'ah-automation-stdio-'));
    try {
      const { link, stderr } = makeLink();
      const proc = new FakeProcess();
      const exits: number[] = [];
      const logFilePath = join(dir, 'nested', 'automation-main-errors.log');
      installAutomationCrashHandlers({
        link,
        exit: code => exits.push(code),
        proc,
        logFilePath: () => logFilePath,
      });

      proc.emit('uncaughtException', new Error('kaboom'), 'uncaughtException');
      proc.emit('uncaughtException', new Error('second'), 'uncaughtException');

      expect(exits).toEqual([AUTOMATION_UNCAUGHT_EXCEPTION_EXIT_CODE]);
      expect(stderr.chunks.join('')).toContain('kaboom');
      const log = await readFile(logFilePath, 'utf8');
      expect(log).toContain('uncaught exception (uncaughtException): Error: kaboom');
      expect(log).toContain('second');
    } finally {
      await rm(dir, { recursive: true, force: true });
    }
  });

  test('logs unhandled rejections without exiting', () => {
    const { link, stderr } = makeLink();
    const proc = new FakeProcess();
    const exits: number[] = [];
    installAutomationCrashHandlers({ link, exit: code => exits.push(code), proc });

    proc.emit('unhandledRejection', new Error('late rejection'));

    expect(exits).toEqual([]);
    expect(stderr.chunks.join('')).toContain('late rejection');
  });

  test('uninstall removes both handlers', () => {
    const { link } = makeLink();
    const proc = new FakeProcess();
    const uninstall = installAutomationCrashHandlers({ link, exit: () => undefined, proc });
    expect(proc.listenerCount('uncaughtException')).toBe(1);
    expect(proc.listenerCount('unhandledRejection')).toBe(1);
    uninstall();
    expect(proc.listenerCount('uncaughtException')).toBe(0);
    expect(proc.listenerCount('unhandledRejection')).toBe(0);
  });
});

test.describe('armShutdownDeadline', () => {
  test('fires after the deadline unless disarmed', async () => {
    let fired = 0;
    armShutdownDeadline(10, () => fired++);
    const disarm = armShutdownDeadline(10, () => fired++);
    disarm();
    await new Promise(resolve => setTimeout(resolve, 50));
    expect(fired).toBe(1);
  });
});

// ============================================================================
// Real pipes: the parent goes away
// ============================================================================

/**
 * Child program: on stdin EOF it behaves like the automation server's old
 * shutdown path — it keeps writing protocol lines to stdout (whose reader is
 * gone) for a while and then exits 0. `useLink` selects the supervised path.
 */
function childSource(useLink: boolean): string {
  return `
import { AutomationStdioLink, installAutomationCrashHandlers } from ${JSON.stringify(
    join(process.cwd(), 'src/main/automation-stdio.ts'),
  )};

const useLink = ${useLink};
let link = null;
if (useLink) {
  link = new AutomationStdioLink({ watchdogIntervalMs: 0 });
  installAutomationCrashHandlers({ link, exit: code => process.exit(code) });
  link.onParentGone(reason => {
    process.stderr.write('parent gone: ' + reason + '\\n');
  });
  link.attach();
}
const write = line => (link ? link.writeLine(line) : process.stdout.write(line + '\\n'));

write('{"method":"ready"}');
process.stdin.resume();
process.stdin.on('end', () => {
  let n = 0;
  const timer = setInterval(() => {
    write(JSON.stringify({ method: 'shutdown', n: n++ }));
    if (n === 20) {
      clearInterval(timer);
      process.exit(0);
    }
  }, 10);
});
`;
}

async function runOrphanedChild(
  useLink: boolean,
): Promise<{ code: number | null; signal: NodeJS.Signals | null; stderr: string }> {
  const dir = await mkdtemp(join(tmpdir(), 'ah-automation-stdio-child-'));
  try {
    const entry = join(dir, 'child.mjs');
    const bundle = join(dir, 'child.bundle.mjs');
    await writeFile(entry, childSource(useLink));
    await build({
      entryPoints: [entry],
      outfile: bundle,
      bundle: true,
      platform: 'node',
      format: 'esm',
      target: 'node20',
      logLevel: 'silent',
    });

    const child = spawn(process.execPath, [bundle], { stdio: ['pipe', 'pipe', 'pipe'] });
    let stderr = '';
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', (chunk: string) => (stderr += chunk));

    // Wait for the ready line, then drop both pipe ends the way a SIGKILLed
    // parent does: stdin sees EOF and stdout loses its only reader.
    await new Promise<void>((resolve, reject) => {
      child.stdout.once('data', () => resolve());
      child.once('error', reject);
    });
    child.stdout.destroy();
    child.stdin.end();

    return await new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        child.kill('SIGKILL');
        reject(new Error('child did not exit after its parent link closed'));
      }, 10_000);
      child.once('exit', (code, signal) => {
        clearTimeout(timer);
        resolve({ code, signal, stderr });
      });
    });
  } finally {
    await rm(dir, { recursive: true, force: true });
  }
}

test.describe('orphaned child over real pipes', () => {
  test('without the link, writing after the reader is gone is an uncaught EPIPE', async () => {
    const result = await runOrphanedChild(false);
    // This is the exception Electron turns into a modal dialog.
    expect(result.code).not.toBe(0);
    expect(result.stderr).toMatch(/EPIPE/);
  });

  test('with the link, the child notices the parent is gone and exits cleanly', async () => {
    const result = await runOrphanedChild(true);
    expect(result.code).toBe(0);
    expect(result.stderr).toMatch(/parent gone: stdout pipe closed \((EPIPE|ECONNRESET|EOF)\)/);
    expect(result.stderr).not.toMatch(/uncaught exception/);
  });
});
