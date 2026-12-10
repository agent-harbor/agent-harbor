/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * VCP-M1c's ring across tabs and browsers, against the real hub and call
 * engine (milestones/2026-11-27-Voice-Calls-In-Product.milestones.org):
 *
 * - `vcp_1c_two_tabs_one_answer` (specs/WebUI-PRD.md WCALL-AREQ2): two tabs
 *   of one browser and a tab of another all ring an urgent call; of the first
 *   browser's two tabs exactly one plays the tone; Answer in one ends the ring
 *   on the other two within 1 s ("Answered on …"); the microphone is asked
 *   once in all.
 * - `vcp_1c_denied_microphone` (WCALL-AREQ3): a refused microphone leaves the
 *   ring ringing, with "The microphone is blocked", the help link and Text me
 *   instead, and the call is not answered.
 *
 * Everything is real as in test_call_survives_navigation.spec.ts: the
 * conductor as the call engine, an `ah server start` hub pointed at it, signed
 * in with the hub's password; one hub for the file.
 *
 * Mocks, and why: an init script counts each page's `getUserMedia` calls and
 * the tone's oscillators (Web Audio), since the browser exposes neither; the
 * tone stays muted (playwright.config.ts). For the denied microphone the init
 * script makes `getUserMedia` refuse, as a browser does when the user blocks
 * it: Chromium's fake device would grant it, and a real prompt cannot be
 * answered in an automated run.
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { expect, test, type Browser, type BrowserContext, type Page } from '@playwright/test';

import { ENGINE_TOKEN, startConductor, type Conductor } from './conductor';
import {
  TestLog,
  ensure,
  removeRoot,
  runAh,
  startHub,
  tempRoot,
  type Hub,
} from '../shf-m14/fleet-harness';

const PASSWORD = 'webui-calls-test-password';

/** Counts each page's microphone requests and tone oscillators; optionally refuses the microphone. */
function countingScript(refuseMicrophone: boolean): string {
  return `(() => {
    window.__calls = { getUserMedia: 0, oscillators: 0, oscillatorAt: [], channel: [], seen: [] };
    // What the tab agreement saw (ring-tab-leader.ts), for the log when a check fails.
    const Channel = window.BroadcastChannel;
    if (Channel) {
      window.BroadcastChannel = class extends Channel {
        constructor(name) {
          super(name);
          this.addEventListener('message', event =>
            window.__calls.channel.push(['in', Date.now(), JSON.stringify(event.data)]),
          );
        }
        postMessage(message) {
          window.__calls.channel.push(['out', Date.now(), JSON.stringify(message)]);
          return super.postMessage(message);
        }
      };
    }
    const note = what => window.__calls.seen.push([what, Date.now(), document.visibilityState, document.hasFocus()]);
    note('start');
    window.addEventListener('focus', () => note('focus'));
    window.addEventListener('blur', () => note('blur'));
    document.addEventListener('visibilitychange', () => note('visibility'));
    const media = navigator.mediaDevices;
    if (media && media.getUserMedia) {
      const original = media.getUserMedia.bind(media);
      media.getUserMedia = constraints => {
        window.__calls.getUserMedia += 1;
        return ${refuseMicrophone}
          ? Promise.reject(new DOMException('Permission denied', 'NotAllowedError'))
          : original(constraints);
      };
    }
    const Context = window.AudioContext;
    if (Context) {
      const create = Context.prototype.createOscillator;
      Context.prototype.createOscillator = function () {
        window.__calls.oscillators += 1;
        if (window.__calls.oscillatorAt.length < 4) window.__calls.oscillatorAt.push(Date.now());
        return create.call(this);
      };
    }
  })();`;
}

function counts(page: Page): Promise<{ getUserMedia: number; oscillators: number }> {
  return page.evaluate(
    () => (window as unknown as { __calls: { getUserMedia: number; oscillators: number } }).__calls,
  );
}

async function signedInContext(
  browser: Browser,
  hub: Hub,
  refuseMicrophone = false,
): Promise<BrowserContext> {
  const context = await browser.newContext({ permissions: ['microphone'] });
  await context.addInitScript(countingScript(refuseMicrophone));
  const page = await context.newPage();
  await page.goto(`${hub.restBase}/auth/password`, { waitUntil: 'domcontentloaded' });
  await page.locator('#webui-password').fill(PASSWORD);
  await page.getByRole('button', { name: 'Sign in' }).click();
  await expect(page).not.toHaveURL(/\/auth\/password/, { timeout: 120_000 });
  await page.close();
  return context;
}

async function openDashboard(context: BrowserContext, hub: Hub): Promise<Page> {
  const page = await context.newPage();
  await page.goto(`${hub.restBase}/dashboard`, { waitUntil: 'domcontentloaded' });
  await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', { timeout: 120_000 });
  return page;
}

/** Whether the page's ring alert has joined its browser's tab agreement (its `hello` sent). */
function joinedTabAgreement(page: Page): Promise<boolean> {
  return page.evaluate(() =>
    (
      window as unknown as { __calls: { channel: [string, number, string][] } }
    ).__calls.channel.some(([way, , data]) => way === 'out' && data.includes('"focusAt"')),
  );
}

async function urgentCall(hub: Hub, title: string, log: TestLog): Promise<string> {
  const response = await fetch(`${hub.restBase}/api/v1/manager/urgent-calls`, {
    method: 'POST',
    headers: { Authorization: `ApiKey ${hub.apiKey}`, 'Content-Type': 'application/json' },
    body: JSON.stringify({
      title,
      reason: 'irreversible_soon',
      urgency: 'critical',
      whyNow: 'It starts in ten minutes.',
      situation: 'A session is about to force-push dev.',
      questions: ['Stop it?'],
      brief: `# Call brief: ${title}\n`,
    }),
  });
  const body = await response.text();
  log.record(`POST /manager/urgent-calls: ${response.status} ${body}`);
  ensure(response.status === 201, 'the hub places the urgent call', log);
  return (JSON.parse(body) as { callId: string }).callId;
}

test.describe.serial('the ring across tabs and browsers (VCP-M1c)', () => {
  let log: TestLog;
  let root: string;
  let conductor: Conductor | undefined;
  let hub: Hub | undefined;

  test.beforeAll(async () => {
    log = new TestLog('vcp_1c_ring_across_tabs', 'voice-calls');
    root = tempRoot('webui-rings');
    conductor = await startConductor(root, log);
    hub = await startHub(root, log, {
      AH_VOICE_ENGINE_URL: conductor.engineUrl,
      AH_VOICE_ENGINE_TOKEN: ENGINE_TOKEN,
    });
    const passwordFile = path.join(root, 'webui-password.txt');
    fs.writeFileSync(passwordFile, `${PASSWORD}\n`, { mode: 0o600 });
    await runAh(
      'set-password',
      ['server', 'set-password', '--password-file', passwordFile],
      {
        AH_HOME: hub.home,
        HOME: hub.home,
        AH_DAEMON_DB_PATH: path.join(hub.home, 'daemon.sqlite'),
      },
      log,
    );
  });

  test.afterAll(async () => {
    await hub?.proc.stop();
    await conductor?.proc.stop();
    log.record(`log: ${log.path}`);
    removeRoot(root);
  });

  test('vcp_1c_two_tabs_one_answer', async ({ browser }) => {
    ensure(hub, 'the hub started', log);
    const first = await signedInContext(browser, hub);
    const other = await signedInContext(browser, hub);
    try {
      const a1 = await openDashboard(first, hub);
      const a2 = await openDashboard(first, hub);
      const b = await openDashboard(other, hub);
      // Each page's shell starts its ring alert after the page hydrates: ring
      // only once every tab has joined its browser's agreement, so the check
      // below is about the agreement, not about who joined first.
      for (const page of [a1, a2, b]) {
        await expect.poll(() => joinedTabAgreement(page), { timeout: 60_000 }).toBe(true);
      }

      const title = 'A force-push to dev';
      await urgentCall(hub, title, log);
      for (const page of [a1, a2, b]) {
        await expect(page.getByTestId('call-ring-toast')).toContainText(title);
      }
      // One of the first browser's tabs plays the tone; the other rings silently.
      // Every tab joined the agreement before the ring, so no lead changes hands
      // during it: count the tabs that made any tone, over a few bursts (every
      // 3 s; a starved renderer may run several at once).
      await expect
        .poll(async () => (await counts(a1)).oscillators + (await counts(a2)).oscillators, {
          timeout: 15_000,
        })
        .toBeGreaterThan(0);
      await a1.waitForTimeout(4_000);
      const after = [(await counts(a1)).oscillators, (await counts(a2)).oscillators];
      const toneTabs = after.filter(n => n > 0).length;
      log.record(`oscillators of a1, a2 after the first burst and 4 s more: ${after.join(', ')}`);
      log.record(`tabs playing the tone in the first browser: ${toneTabs}`);
      for (const [name, page] of [
        ['a1', a1],
        ['a2', a2],
        ['b', b],
      ] as const) {
        log.record(
          `${name}: ${JSON.stringify(await page.evaluate(() => (window as unknown as { __calls: unknown }).__calls))}`,
        );
      }
      expect(toneTabs, "exactly one of a browser's tabs plays the tone").toBe(1);

      // Answer in one: the ring ends on the others within 1 s.
      await a1
        .getByTestId('call-ring-toast')
        .getByRole('button', { name: /^Answer/ })
        .click();
      const answeredAt = Date.now();
      await expect(a1.getByTestId('active-call-panel')).toBeVisible();
      for (const page of [a2, b]) {
        await expect(page.getByTestId('incoming-notice')).toContainText('Answered on', {
          timeout: 1_000,
        });
      }
      log.record(`the others knew in ${Date.now() - answeredAt} ms`);
      await expect(
        a2.getByTestId('call-ring-toast').getByRole('button', { name: /^Answer/ }),
      ).toHaveCount(0);

      // The microphone was asked once in all: by the tab that answered, whose
      // call captures from that same stream (counted once its capture is live).
      await expect(a1.getByTestId('call-microphone').first()).toHaveAttribute(
        'data-microphone',
        'live',
      );
      const asked = [
        (await counts(a1)).getUserMedia,
        (await counts(a2)).getUserMedia,
        (await counts(b)).getUserMedia,
      ];
      log.record(`getUserMedia calls per tab: ${asked.join(', ')}`);
      expect(asked).toEqual([1, 0, 0]);
      await a1.getByTestId('call-hang-up').click();
    } finally {
      await first.close();
      await other.close();
    }
  });

  test('vcp_1c_denied_microphone', async ({ browser }) => {
    ensure(hub, 'the hub started', log);
    const context = await signedInContext(browser, hub, true);
    try {
      const page = await openDashboard(context, hub);
      const title = 'The release branch is blocked';
      const ringId = await urgentCall(hub, title, log);
      const toast = page.getByTestId('call-ring-toast');
      await expect(toast).toContainText(title);
      await toast.getByRole('button', { name: /^Answer/ }).click();

      // Refused: the ring keeps ringing, says why, and offers the way out.
      await expect(page.getByTestId('incoming-notice')).toContainText('The microphone is blocked');
      await expect(toast.getByRole('link')).toHaveCount(1);
      await expect(toast.getByRole('button', { name: /Text me instead/ })).toBeVisible();
      await expect(page.getByTestId('active-call-panel')).toHaveCount(0);
      const rings = await hub.getJson('/api/v1/voice/rings');
      const ringing = (rings.rings ?? []).map((ring: { ringId: string }) => ring.ringId);
      expect(ringing, 'the call is not answered: it still rings').toContain(ringId);
    } finally {
      await context.close();
    }
  });
});
