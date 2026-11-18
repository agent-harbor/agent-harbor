/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Evidence that a browser voice run neither played audio on a real output
 * device nor opened a real microphone (macOS), from two independent sources
 * sampled while the run lasts:
 *
 * 1. **Per process** (macOS 14.2+): CoreAudio's process objects say which
 *    processes have input or output IO running (coreaudio-io-monitor.py, a
 *    read-only helper on the system python3). Each process is named by its
 *    executable path (`ps -o comm=`), so a run can tell its own browser's
 *    processes from the rest of the host. This is the deciding source.
 * 2. **Per device**: while any process runs a stream on a hardware device,
 *    coreaudiod holds a power assertion naming the device and direction,
 *    listed by `pmset -g assertions` as, for example,
 *    `Resources: audio-out BuiltInSpeakerDevice` (or `audio-in <device>`).
 *    It cannot say which process, so it decides only where the per-process
 *    source is unavailable. pmset(1): https://ss64.com/mac/pmset.html
 *
 * Observed on m4 (2026-11-03): a Chromium started with only `--mute-audio`
 * runs output IO (a CoreAudio process object with output running, and an
 * `audio-out BuiltInSpeakerDevice` assertion) even when it renders silence;
 * with `--disable-audio-output` neither appears. That is why the voice
 * browser passes both switches, and why this is checked on every run.
 *
 * On other platforms the monitor reports `available: false` for both.
 */

import { execFile, spawn, type ChildProcess } from 'child_process';
import { dirname, join } from 'path';
import { fileURLToPath } from 'url';

const HELPER = join(dirname(fileURLToPath(import.meta.url)), 'coreaudio-io-monitor.py');

/**
 * The system tools the monitor runs, by absolute path, never by a bare name
 * looked up in PATH. Two reasons:
 *
 * - **The caller's event loop.** On macOS libuv starts a child with
 *   posix_spawn(2) and, for a bare name, searches PATH itself by calling
 *   posix_spawn once per PATH entry until one does not fail with ENOENT
 *   (`uv__spawn_resolve_and_spawn`,
 *   https://github.com/libuv/libuv/blob/v1.x/src/unix/process.c). That all
 *   runs synchronously on the event loop's thread, and every failed attempt
 *   costs the kernel a process setup. In agent-harbor's dev shell PATH has
 *   222 entries and /usr/bin is the 203rd; on a loaded m4 (1-minute load
 *   40-60) one `execFile('pmset')` blocked Node for 1-3 s, so the monitor,
 *   sampling every 250 ms, kept the process that also drives the browser
 *   (and, in the tests, serves the local voice page) stalled for most of a
 *   run. With the absolute path the same spawn takes milliseconds.
 * - **The evidence.** The isolation verdict should not depend on whichever
 *   `ps` or `pmset` comes first in the caller's PATH (the dev shell's `ps`
 *   is a Nix build).
 *
 * Both are part of the macOS base system (pmset(1), ps(1)); the monitor
 * runs only on macOS.
 */
export const MONITOR_COMMANDS = Object.freeze({
  pmset: '/usr/bin/pmset',
  ps: '/bin/ps',
  python3: '/usr/bin/python3',
});

/** Devices with a running CoreAudio stream, by direction. */
export interface AudioDeviceActivity {
  out: string[];
  in: string[];
}

/** A process that had CoreAudio IO running during the run. */
export interface AudioIoProcess {
  pid: number;
  /** Executable path (`ps -o comm=`), or null when it had already exited. */
  command: string | null;
  input: boolean;
  output: boolean;
  /** Wall-clock epoch ms of the first and last sample that saw it. */
  firstAt: number;
  lastAt: number;
}

/** What a monitor saw over a run. */
export interface AudioDeviceReport {
  /** False when the platform has no `pmset -g assertions` (not macOS). */
  available: boolean;
  /** How many pmset samples were taken (including the baseline). */
  samples: number;
  /** Devices busy before the run started (another program). */
  baseline: AudioDeviceActivity;
  /** Every device seen busy during the run, baseline included. */
  seen: AudioDeviceActivity;
  /** The pmset samples that saw a busy device (first 50), to place a hit in the run. */
  busy: Array<{ at: number } & AudioDeviceActivity>;
  /** The per-process source. */
  processes: {
    available: boolean;
    /** Why it is unavailable, when it is. */
    error?: string;
    samples: number;
    /** Every process seen with IO running. */
    running: AudioIoProcess[];
  };
  /** Sampling errors, if any. */
  errors: string[];
}

/**
 * Parse `pmset -g assertions` output into the devices that have a running
 * audio stream. Lines look like `Resources: audio-out BuiltInSpeakerDevice`;
 * one line may list several resources.
 */
export function parseAudioAssertions(text: string): AudioDeviceActivity {
  const out = new Set<string>();
  const inp = new Set<string>();
  for (const line of text.split('\n')) {
    const m = /Resources:\s*(.*)$/.exec(line);
    if (!m) continue;
    const tokens = m[1].trim().split(/\s+/);
    for (let i = 0; i < tokens.length - 1; i++) {
      if (tokens[i] === 'audio-out') out.add(tokens[i + 1]);
      if (tokens[i] === 'audio-in') inp.add(tokens[i + 1]);
    }
  }
  return { out: [...out].sort(), in: [...inp].sort() };
}

function run(cmd: string, args: string[], timeoutMs = 3000): Promise<string> {
  return new Promise((resolve, reject) => {
    execFile(cmd, args, { timeout: timeoutMs }, (err, stdout) => {
      if (err) reject(err);
      else resolve(stdout);
    });
  });
}

/** Samples the host's audio IO while a run lasts. */
export class AudioDeviceMonitor {
  private readonly intervalMs: number;
  private readonly sample: () => Promise<string>;
  private readonly useHelper: boolean;
  private timer: NodeJS.Timeout | null = null;
  private inFlight: Promise<void> | null = null;
  private readonly seenOut = new Set<string>();
  private readonly seenIn = new Set<string>();
  private baseline: AudioDeviceActivity = { out: [], in: [] };
  private count = 0;
  private readonly errors: string[] = [];
  private readonly busy: AudioDeviceReport['busy'] = [];
  private available = process.platform === 'darwin';
  private helper: ChildProcess | null = null;
  private helperBuffer = '';
  private helperError: string | undefined = undefined;
  private helperSamples = 0;
  private readonly procs = new Map<number, AudioIoProcess>();
  private readonly lookups: Promise<void>[] = [];

  /**
   * @param intervalMs sampling period (default 250 ms; a sound shorter than
   *   that can be missed, which is why the browser is also muted)
   * @param sample source of the pmset listing (tests); defaults to running
   *   `pmset -g assertions`, and with the default the per-process helper runs too
   */
  constructor(intervalMs = 250, sample?: () => Promise<string>) {
    this.intervalMs = intervalMs;
    this.useHelper = !sample;
    this.sample = sample ?? (() => run(MONITOR_COMMANDS.pmset, ['-g', 'assertions']));
  }

  private async takeSample(): Promise<AudioDeviceActivity | null> {
    try {
      const at = Date.now();
      const activity = parseAudioAssertions(await this.sample());
      this.count++;
      activity.out.forEach(d => this.seenOut.add(d));
      activity.in.forEach(d => this.seenIn.add(d));
      if ((activity.out.length || activity.in.length) && this.busy.length < 50) {
        this.busy.push({ at, ...activity });
      }
      return activity;
    } catch (err) {
      if (this.errors.length < 5) this.errors.push(String((err as Error).message ?? err));
      return null;
    }
  }

  private onHelperLine(line: string): void {
    let msg: { at?: number; running?: Array<[number, boolean, boolean]>; error?: string };
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    if (msg.error) {
      this.helperError = msg.error;
      return;
    }
    if (typeof msg.at !== 'number' || !Array.isArray(msg.running)) return;
    this.helperSamples++;
    for (const [pid, input, output] of msg.running) {
      const known = this.procs.get(pid);
      if (known) {
        known.input ||= input;
        known.output ||= output;
        known.lastAt = msg.at;
      } else {
        const proc: AudioIoProcess = {
          pid,
          command: null,
          input,
          output,
          firstAt: msg.at,
          lastAt: msg.at,
        };
        this.procs.set(pid, proc);
        // Name it while it still runs.
        this.lookups.push(
          run(MONITOR_COMMANDS.ps, ['-o', 'comm=', '-p', String(pid)])
            .then(out => {
              proc.command = out.trim() || null;
            })
            .catch(() => undefined),
        );
      }
    }
  }

  private startHelper(): void {
    try {
      const child = spawn(
        MONITOR_COMMANDS.python3,
        ['-I', HELPER, String(Math.min(this.intervalMs, 200))],
        {
          stdio: ['pipe', 'pipe', 'pipe'],
        },
      );
      child.stdout!.setEncoding('utf8');
      child.stdout!.on('data', (chunk: string) => {
        this.helperBuffer += chunk;
        let nl: number;
        while ((nl = this.helperBuffer.indexOf('\n')) >= 0) {
          this.onHelperLine(this.helperBuffer.slice(0, nl));
          this.helperBuffer = this.helperBuffer.slice(nl + 1);
        }
      });
      child.on('error', err => {
        this.helperError ??= `helper failed to start: ${err.message}`;
      });
      this.helper = child;
    } catch (err) {
      this.helperError = `helper failed to start: ${(err as Error).message}`;
    }
  }

  /** Take the baseline and start sampling. */
  async start(): Promise<void> {
    if (!this.available || this.timer) return;
    if (this.useHelper) this.startHelper();
    const first = await this.takeSample();
    if (!first && this.count === 0) {
      this.available = false;
      return;
    }
    this.baseline = first ?? { out: [], in: [] };
    this.timer = setInterval(() => {
      if (this.inFlight) return;
      this.inFlight = this.takeSample().then(() => {
        this.inFlight = null;
      });
    }, this.intervalMs);
  }

  /** Stop sampling (after one last sample) and report. */
  async stop(): Promise<AudioDeviceReport> {
    if (this.timer) {
      clearInterval(this.timer);
      this.timer = null;
      if (this.inFlight) await this.inFlight;
      await this.takeSample();
    }
    if (this.helper) {
      const child = this.helper;
      this.helper = null;
      // Closing stdin ends the helper; wait for its last lines.
      await new Promise<void>(resolve => {
        const done = setTimeout(() => {
          child.kill('SIGKILL');
          resolve();
        }, 3000);
        child.once('close', () => {
          clearTimeout(done);
          resolve();
        });
        child.stdin!.end();
      });
      if (this.helperBuffer.trim()) this.onHelperLine(this.helperBuffer);
      await Promise.all(this.lookups);
    }
    const processesAvailable = this.useHelper && this.helperSamples > 0 && !this.helperError;
    return {
      available: this.available,
      samples: this.count,
      baseline: this.baseline,
      seen: { out: [...this.seenOut].sort(), in: [...this.seenIn].sort() },
      busy: [...this.busy],
      processes: {
        available: processesAvailable,
        ...(processesAvailable
          ? {}
          : { error: this.helperError ?? (this.useHelper ? 'no samples' : 'not sampled') }),
        samples: this.helperSamples,
        running: [...this.procs.values()].sort((a, b) => a.firstAt - b.firstAt),
      },
      errors: [...this.errors],
    };
  }
}

/**
 * The processes of the browser installed under `browserRoot` (its app bundle
 * or binary directory) that ran CoreAudio IO during the run.
 */
export function browserAudioProcesses(
  report: AudioDeviceReport,
  browserRoot: string,
): AudioIoProcess[] {
  return report.processes.running.filter(
    p => p.command !== null && p.command.startsWith(browserRoot),
  );
}

/**
 * Where a browser's processes live: the `.app` bundle for a macOS app
 * binary, otherwise the binary's directory.
 */
export function browserRootOf(executablePath: string): string {
  const app = executablePath.indexOf('.app/');
  return app >= 0 ? executablePath.slice(0, app + 4) : dirname(executablePath);
}

/**
 * True when the run is shown not to have touched a real audio device: per
 * process, none of the browser's processes ran IO; without the per-process
 * source, no device was busy at any pmset sample.
 */
export function noRealAudioDevice(report: AudioDeviceReport, browserRoot: string): boolean {
  if (!report.available) return false;
  if (report.processes.available) {
    return report.processes.samples > 0 && browserAudioProcesses(report, browserRoot).length === 0;
  }
  return report.samples > 0 && !report.seen.out.length && !report.seen.in.length;
}
