/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VUC-D1.6: the staged agent-call page end to end, in a real browser, against
 * the real call server (PoC/voice-mode/conductor/call_server.py) serving the
 * prebuilt labs bundle, with real turn detection and the fake talker.
 *
 * No microphone is opened and nothing is played (VUC-D1's rules):
 * - getUserMedia is replaced in the page by an init script that returns a
 *   MediaStream from an oscillator (AudioContext.createMediaStreamDestination),
 *   and counts its calls; no browser flag or fake-device switch is used.
 * - Every audio connection to an AudioContext's destination is routed into a
 *   muted gain node instead, so the ring tone and the talker's voice are
 *   computed but never reach a speaker.
 * The fake talker (no GPU) stands in for MiniCPM-o: what is under test is the
 * page and the server's protocol, not the model.
 *
 * Prerequisite: the labs bundle, `VITE_AH_LABS=1 just webui-build-csr`
 * (webui/app/dist/client). Run from webui/e2e-tests in the dev shell:
 * `node ../../node_modules/playwright/cli.js test --project call-demo-labs`.
 */

import { test, expect } from '@playwright/test';
import { spawn, type ChildProcess } from 'node:child_process';
import { existsSync, mkdtempSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';

const ROOT = resolve(__dirname, '../../..');
const BUNDLE = join(ROOT, 'webui/app/dist/client');
const SERVERS = join(ROOT, 'PoC/voice-mode/call-demo/e2e-servers.sh');

let servers: ChildProcess | null = null;
let baseUrl = '';

test.describe.configure({ mode: 'serial', timeout: 240_000 });

test.beforeAll(async () => {
  if (!existsSync(join(BUNDLE, 'index.html'))) {
    throw new Error(`no labs bundle at ${BUNDLE}: run VITE_AH_LABS=1 just webui-build-csr first`);
  }
  const dir = mkdtempSync(join(tmpdir(), 'call-demo-e2e-'));
  const portFile = join(dir, 'port');
  servers = spawn(SERVERS, [BUNDLE, portFile], { stdio: 'ignore' });
  const deadline = Date.now() + 180_000; // the first run enters the prototypes' dev shell
  while (!existsSync(portFile) || !readFileSync(portFile, 'utf8').trim()) {
    if (servers.exitCode !== null) throw new Error(`e2e-servers.sh exited ${servers.exitCode}`);
    if (Date.now() > deadline) throw new Error('the call server did not start');
    await new Promise(r => setTimeout(r, 250));
  }
  baseUrl = `http://127.0.0.1:${readFileSync(portFile, 'utf8').trim()}`;
});

test.afterAll(() => {
  // Only the process this test started; its trap stops the two servers it started.
  if (servers?.pid) process.kill(servers.pid, 'SIGTERM');
});

/** The page's microphone and speakers, replaced before any page script runs. */
const NO_MIC_NO_SPEAKER = () => {
  const w = window as unknown as Record<string, unknown>;
  w.__gumCalls = 0;
  w.__tracksStopped = 0;
  const connect = AudioNode.prototype.connect;
  const muted = new WeakMap<BaseAudioContext, GainNode>();
  AudioNode.prototype.connect = function (this: AudioNode, dest: unknown, ...rest: unknown[]) {
    if (dest instanceof AudioDestinationNode) {
      let gain = muted.get(this.context);
      if (!gain) {
        gain = this.context.createGain();
        gain.gain.value = 0;
        connect.call(gain, dest);
        muted.set(this.context, gain);
      }
      return connect.call(this, gain);
    }
    return (connect as (...a: unknown[]) => unknown).call(this, dest, ...rest);
  } as typeof AudioNode.prototype.connect;
  Object.defineProperty(navigator, 'mediaDevices', {
    configurable: true,
    value: {
      getUserMedia: async () => {
        w.__gumCalls = (w.__gumCalls as number) + 1;
        const ctx = new AudioContext();
        const osc = ctx.createOscillator();
        const dest = ctx.createMediaStreamDestination();
        osc.connect(dest);
        osc.start();
        for (const track of dest.stream.getTracks()) {
          const stop = track.stop.bind(track);
          track.stop = () => {
            w.__tracksStopped = (w.__tracksStopped as number) + 1;
            stop();
          };
        }
        return dest.stream;
      },
    },
  });
};

test('vuc_d1_labs_page: stage, ring without capture, answer, hear the opening, hang up', async ({
  page,
}) => {
  await page.addInitScript(NO_MIC_NO_SPEAKER);
  await page.goto(`${baseUrl}/labs/call-demo`);
  await expect(page.getByRole('heading', { name: 'Agent call demo' })).toBeVisible({
    timeout: 60_000,
  });
  await expect(page.getByTestId('call-demo-phase')).toHaveText('idle');

  // The fake talker stands in for MiniCPM-o; the page's default is the cascade.
  await page.getByLabel('Talker').selectOption('minicpm');
  await page.getByRole('button', { name: 'Stage call' }).click();
  const card = page.getByTestId('incoming-call');
  await expect(card).toBeVisible();
  await expect(card).toContainText('infra#2492');
  await expect(page.getByTestId('incoming-why-now')).toBeVisible();
  // Ringing captures nothing.
  expect(await page.evaluate(() => (window as unknown as { __gumCalls: number }).__gumCalls)).toBe(
    0,
  );

  await page.getByRole('button', { name: 'Answer' }).click();
  await expect(page.getByTestId('call-panel')).toBeVisible();
  expect(await page.evaluate(() => (window as unknown as { __gumCalls: number }).__gumCalls)).toBe(
    1,
  );
  await expect(page.getByTestId('call-mic')).toHaveText('Microphone on');
  // The talker speaks first (the fake talker answers the opening item with a canned
  // acknowledgement); its words and its latency reach the page.
  await expect(page.getByTestId('call-transcript')).toContainText(/Agent: \S+/, {
    timeout: 60_000,
  });
  await expect(page.getByTestId('call-timings')).toContainText('opening', { timeout: 30_000 });
  await expect(page.getByTestId('call-brief')).toContainText('sources/infra-2492.json');

  await page.getByRole('button', { name: 'Hang up' }).click();
  await expect(page.getByTestId('call-ended')).toHaveText('You hung up.', { timeout: 30_000 });
  await expect(page.getByTestId('call-mic')).toHaveText('Microphone off');
  expect(
    await page.evaluate(() => (window as unknown as { __tracksStopped: number }).__tracksStopped),
  ).toBeGreaterThan(0);
  // A second call can be staged after the first ended.
  await expect(page.getByRole('button', { name: 'Stage call' })).toBeEnabled();
});

test('vuc_d1_labs_page: decline captures nothing', async ({ page }) => {
  await page.addInitScript(NO_MIC_NO_SPEAKER);
  await page.goto(`${baseUrl}/labs/call-demo`);
  await expect(page.getByTestId('call-demo-phase')).toHaveText('idle', { timeout: 60_000 });
  await page.getByLabel('Talker').selectOption('minicpm');
  await page.getByRole('button', { name: 'Stage call' }).click();
  await expect(page.getByTestId('incoming-call')).toBeVisible();
  await page.getByRole('button', { name: 'Decline' }).click();
  await expect(page.getByTestId('incoming-call')).toBeHidden();
  await expect(page.getByTestId('call-demo-phase')).toHaveText('idle');
  expect(await page.evaluate(() => (window as unknown as { __gumCalls: number }).__gumCalls)).toBe(
    0,
  );
});
