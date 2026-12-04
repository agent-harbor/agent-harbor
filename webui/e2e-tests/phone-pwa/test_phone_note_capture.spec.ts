/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * PHN-M4 (milestones/2026-11-27-Agent-Harbor-Phone.milestones.org): rough-note
 * capture on the phone (specs/Phone-PWA.md § Voice Notes on the Phone;
 * specs/Communication-Channels.md § Rough Notes).
 *
 * `phn_m4_note_capture_e2e`: an emulated Pixel 7 opens `/notes/new` from the
 * shortcut, goes offline, records a note and stops: the page says "Noted" and
 * the note waits in IndexedDB. Back online, the note is uploaded, the hub keeps
 * it as an unreviewed draft with a redacted transcript, and the phone's copy is
 * gone. The note's files on the hub are private and hold no secret. The
 * Notes page (PHN-M5, specs/WebUI-PRD.md WNOTES-AREQ1) lists it with its
 * redacted transcript, and its Delete, once confirmed, removes the note's
 * files on the hub.
 *
 * Real: the workstation daemon (`ah server start`, its own data directory),
 * the CSR WebUI it serves, Chromium's microphone (its fake capture device,
 * reading a WAV this test writes), IndexedDB, the network switch.
 *
 * One stand-in: the hub's speech recognition is its deterministic fixture
 * provider (`AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT`), which returns a fixed
 * transcript, because the test checks what the hub does with a transcript
 * (redaction, storage, listing), not recognition quality, which
 * Voice-Transcription's own suites measure. The fixture text carries an API
 * key so that the redaction is checked on the real path.
 *
 * `phn_m1_worker_note_upload_e2e` (§ The Service Worker: "uploads queued notes
 * when the network returns"): a note recorded offline makes the page register
 * a Background Sync; with the app closed and the network back, the sync makes
 * the worker upload the note, and the phone's copy is gone. The sync is fired
 * through CDP `ServiceWorker.dispatchSyncEvent`, the event the browser fires.
 *
 * `phn_m4_note_queue_write_failure` (§ Voice Notes on the Phone, durability):
 * the control note, with a working queue, is "Noted" and queued; then, with
 * queue writes failing, a second note is not "Noted": the page says it was not
 * saved and keeps it in memory. When the network returns both reach the hub
 * and the page says "Noted"; both carry the page in focus it was opened from
 * (`?from=`). The failing writes are this test's one stand-in:
 * a script added before the page loads makes `IDBObjectStore.put` throw
 * `QuotaExceededError` once the test sets a flag, because no browser setting
 * fills the quota on demand.
 *
 * Chromium only: WebKit has no fake capture device that reads a file and no
 * Background Sync; the iPhone's microphone and its next-launch upload are part
 * of the real-device run (PHN-M6).
 */

import * as fs from 'node:fs';
import * as path from 'node:path';

import { chromium, devices, expect, test, type Page } from '@playwright/test';

import { TestLog, removeRoot, startWorkstation, tempRoot } from '../shf-m14/fleet-harness';

/** Not a real key: the Anthropic key shape, which the redaction detects. */
const FIXTURE_SECRET = 'sk-ant-api03-' + 'Q'.repeat(40);
const FIXTURE_TRANSCRIPT = `remind me to rotate ${FIXTURE_SECRET} after the demo`;

/** Two seconds of a 440 Hz tone as 48 kHz mono 16-bit WAV. */
function toneWav(): Buffer {
  const rate = 48_000;
  const samples = rate * 2;
  const wav = Buffer.alloc(44 + samples * 2);
  wav.write('RIFF', 0);
  wav.writeUInt32LE(36 + samples * 2, 4);
  wav.write('WAVE', 8);
  wav.write('fmt ', 12);
  wav.writeUInt32LE(16, 16);
  wav.writeUInt16LE(1, 20);
  wav.writeUInt16LE(1, 22);
  wav.writeUInt32LE(rate, 24);
  wav.writeUInt32LE(rate * 2, 28);
  wav.writeUInt16LE(2, 32);
  wav.writeUInt16LE(16, 34);
  wav.write('data', 36);
  wav.writeUInt32LE(samples * 2, 40);
  for (let i = 0; i < samples; i += 1) {
    wav.writeInt16LE(Math.round(Math.sin((2 * Math.PI * 440 * i) / rate) * 8000), 44 + i * 2);
  }
  return wav;
}

/** Every file under `dir`, recursively. */
function filesUnder(dir: string): string[] {
  if (!fs.existsSync(dir)) return [];
  return fs.readdirSync(dir, { withFileTypes: true }).flatMap(entry => {
    const full = path.join(dir, entry.name);
    return entry.isDirectory() ? filesUnder(full) : [full];
  });
}

/** Chromium whose microphone is its fake capture device reading `wavPath`. */
function launchWithFakeMicrophone(wavPath: string) {
  return chromium.launch({
    args: [
      '--no-sandbox',
      '--disable-dev-shm-usage',
      '--no-zygote',
      '--use-fake-ui-for-media-stream',
      '--use-fake-device-for-media-stream',
      `--use-file-for-fake-audio-capture=${wavPath}`,
    ],
    ...(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE
      ? { executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE }
      : {}),
  });
}

/** How many notes wait in the page origin's IndexedDB queue. */
function pendingNotes(page: Page): Promise<number> {
  return page.evaluate(
    () =>
      new Promise<number>((resolve, reject) => {
        const open = indexedDB.open('ah-voice-notes', 1);
        open.onupgradeneeded = () => open.result.createObjectStore('pending', { keyPath: 'id' });
        open.onerror = () => reject(open.error);
        open.onsuccess = () => {
          const count = open.result
            .transaction('pending', 'readonly')
            .objectStore('pending')
            .count();
          count.onsuccess = () => {
            resolve(count.result);
            open.result.close();
          };
          count.onerror = () => reject(count.error);
        };
      }),
  );
}

/** Record one note of about 1.5 s on the open capture page, and wait for "Noted". */
async function recordNote(page: Page) {
  await page.getByTestId('new-note-record').click();
  await expect(page.getByTestId('new-note-elapsed')).toBeVisible();
  await expect
    .poll(async () =>
      Number(await page.getByTestId('new-note-level').getAttribute('aria-valuenow')),
    )
    .toBeGreaterThan(0);
  await page.waitForTimeout(1_500);
  await page.getByTestId('new-note-record').click();
  await expect(page.getByTestId('new-note-noted')).toHaveText('Noted');
}

/**
 * Waits until the capture page itself is drawn. `data-hydrated` is set when
 * the app's root mounts, before the router has fetched the route's own code
 * (`/notes/new`'s chunk and the `(app)` layout's); going offline in between
 * fails those imports, and the app shows its "newer version" page instead.
 */
async function captureReady(page: Page): Promise<void> {
  await expect(page.getByTestId('new-note-record')).toBeVisible({ timeout: 120_000 });
}

test('phn_m4_note_capture_e2e', async ({ browserName }) => {
  test.skip(browserName !== 'chromium', 'WebKit has no fake microphone that reads a file');
  const log = new TestLog('phn_m4_note_capture_e2e', 'phone-pwa');
  const root = tempRoot('phone-pwa-notes');
  const dataHome = path.join(root, 'xdg-data');
  const wavPath = path.join(root, 'note.wav');
  fs.writeFileSync(wavPath, toneWav());
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  const browser = await launchWithFakeMicrophone(wavPath);
  try {
    workstation = await startWorkstation(root, undefined, log, {
      AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT: FIXTURE_TRANSCRIPT,
      // The hub keeps notes under $XDG_DATA_HOME; never the user's own.
      XDG_DATA_HOME: dataHome,
    });
    const base = workstation.restUrl;
    const context = await browser.newContext({
      ...devices['Pixel 7'],
      permissions: ['microphone'],
    });
    const page = await context.newPage();
    page.on('pageerror', error => log.record(`pageerror: ${String(error)}`));
    await page.goto(await workstation.loginUrl());
    await page.goto(`${base}/notes/new?source=shortcut`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const pending = () => pendingNotes(page);

    // Offline: the note is recorded and kept on the phone.
    await captureReady(page);
    await context.setOffline(true);
    await recordNote(page);
    expect(await pending()).toBe(1);
    expect(filesUnder(dataHome)).toEqual([]);

    // Online again: uploaded, acknowledged, and gone from the phone.
    await context.setOffline(false);
    await expect.poll(pending, { timeout: 60_000 }).toBe(0);

    const listed = await page.request.get(`${base}/api/v1/voice/notes?status=unreviewed`);
    expect(listed.status()).toBe(200);
    const { notes } = await listed.json();
    log.record(`notes: ${JSON.stringify(notes)}`);
    expect(notes).toHaveLength(1);
    const [stored] = notes;
    expect(stored).toMatchObject({
      surface: 'phone-shortcut',
      status: 'unreviewed',
      audio_kept: true,
    });
    expect(stored.transcript).toContain('remind me to rotate [REDACTED:');
    expect(stored.transcript).not.toContain(FIXTURE_SECRET);
    expect(stored.redactions).toBe(1);

    // Its audio is served while kept: 16 kHz mono WAV, about the recorded length.
    const audio = await page.request.get(`${base}/api/v1/voice/notes/${stored.id}/audio`);
    expect(audio.status()).toBe(200);
    const wav = await audio.body();
    expect(wav.subarray(0, 4).toString()).toBe('RIFF');
    expect(wav.readUInt32LE(24)).toBe(16_000);
    expect(wav.length).toBeGreaterThan(44 + 16_000 * 2);

    // A repeated upload with the same id is the same note, not a second one.
    const repeat = await page.request.post(`${base}/api/v1/voice/notes`, {
      headers: {
        'Content-Type': 'audio/wav',
        'X-AH-Note-Id': stored.id,
        'X-AH-Captured-At': stored.captured_at,
        'X-AH-Surface': 'phone-shortcut',
        'X-AH-Requested-With': 'webui',
      },
      data: wav,
    });
    expect(repeat.status()).toBe(200);
    expect(
      (await (await page.request.get(`${base}/api/v1/voice/notes?status=all`)).json()).notes,
    ).toHaveLength(1);

    // On the hub, the files are private and the secret is nowhere in them.
    const files = filesUnder(dataHome);
    log.record(`hub files: ${files.join(' ')}`);
    expect(files.filter(f => f.endsWith('.json'))).toHaveLength(1);
    expect(files.filter(f => f.endsWith('.wav'))).toHaveLength(1);
    for (const file of files) {
      expect(fs.statSync(file).mode & 0o777, file).toBe(0o600);
      expect(fs.readFileSync(file).includes(FIXTURE_SECRET), file).toBe(false);
    }
    expect(fs.statSync(path.dirname(files[0]!)).mode & 0o777).toBe(0o700);

    // The Notes page lists it (WebUI-PRD.md WNOTES-AREQ1): the redacted
    // transcript, the secret removed, the audio; Delete, once confirmed,
    // deletes the note and its files on the hub.
    await page.goto(`${base}/notes`, { waitUntil: 'domcontentloaded' });
    const item = page.getByTestId('notes-item');
    await expect(item).toHaveCount(1, { timeout: 120_000 });
    await expect(item.getByTestId('notes-item-transcript')).toContainText(
      'remind me to rotate [REDACTED:',
    );
    await expect(item.getByTestId('notes-item-transcript')).not.toContainText(FIXTURE_SECRET);
    await expect(item.getByTestId('notes-item-redactions')).toHaveText('1 secret removed');
    await expect(item.getByTestId('notes-item-surface')).toHaveText('phone-shortcut');
    await expect(item.getByTestId('notes-item-audio')).toHaveAttribute(
      'src',
      `/api/v1/voice/notes/${stored.id}/audio`,
    );
    await item.getByTestId('notes-item-delete').click();
    expect(filesUnder(dataHome)).toHaveLength(2);
    await item.getByTestId('notes-item-delete-confirm').click();
    await expect(page.getByTestId('notes-empty')).toHaveText('No unreviewed notes');
    expect(filesUnder(dataHome)).toEqual([]);
    await context.close();
  } finally {
    await browser.close();
    await workstation?.proc.stop();
    removeRoot(root);
  }
});

test('phn_m1_worker_note_upload_e2e', async ({ browserName }) => {
  test.skip(browserName !== 'chromium', 'WebKit has no Background Sync and no fake microphone');
  const log = new TestLog('phn_m1_worker_note_upload_e2e', 'phone-pwa');
  const root = tempRoot('phone-pwa-worker-notes');
  const wavPath = path.join(root, 'note.wav');
  fs.writeFileSync(wavPath, toneWav());
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  const browser = await launchWithFakeMicrophone(wavPath);
  try {
    workstation = await startWorkstation(root, undefined, log, {
      AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT: 'a note uploaded by the worker',
      XDG_DATA_HOME: path.join(root, 'xdg-data'),
    });
    const base = workstation.restUrl;
    // Chrome allows Background Sync by default (a phone's Chrome does); a
    // Playwright context grants only what it lists, so it is listed.
    const context = await browser.newContext({
      ...devices['Pixel 7'],
      permissions: ['microphone', 'background-sync'],
    });
    const page = await context.newPage();
    page.on('pageerror', error => log.record(`pageerror: ${String(error)}`));
    const cdp = await context.newCDPSession(page);
    const registrations = new Map<string, string>();
    cdp.on('ServiceWorker.workerRegistrationUpdated', event => {
      for (const r of event.registrations) registrations.set(r.scopeURL, r.registrationId);
    });
    await cdp.send('ServiceWorker.enable');

    await page.goto(await workstation.loginUrl());
    await page.goto(`${base}/notes/new`, { waitUntil: 'domcontentloaded' });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    // The worker controls the page (installing caches the whole shell).
    await expect
      .poll(() => page.evaluate(() => navigator.serviceWorker.controller !== null), {
        timeout: 180_000,
      })
      .toBe(true);

    // Offline, the upload keeps the note and asks the worker for a sync.
    await captureReady(page);
    await context.setOffline(true);
    await recordNote(page);
    expect(await pendingNotes(page)).toBe(1);
    await expect
      .poll(() =>
        page.evaluate(async () => {
          const registration = await navigator.serviceWorker.ready;
          return (
            registration as unknown as { sync: { getTags(): Promise<string[]> } }
          ).sync.getTags();
        }),
      )
      .toContain('ah-notes-upload');

    // The app is closed: no page of it is left to upload at launch or online.
    await page.goto('about:blank');
    await context.setOffline(false);
    const registrationId = registrations.get(`${base}/`);
    expect(registrationId, 'the app worker registration').toBeTruthy();
    // The browser fires the sync once online; CDP fires the same event at
    // once, so the test does not wait on the browser's own schedule.
    await cdp.send('ServiceWorker.dispatchSyncEvent', {
      origin: base,
      registrationId: registrationId!,
      tag: 'ah-notes-upload',
      lastChance: false,
    });

    // The worker uploaded it: the hub lists it and the phone's copy is gone.
    await expect
      .poll(
        async () =>
          (await (await page.request.get(`${base}/api/v1/voice/notes?status=all`)).json()).notes
            .length,
        { timeout: 60_000 },
      )
      .toBe(1);
    // Read the queue from a same-origin document that runs no app code.
    await page.goto(`${base}/manifest.webmanifest`);
    expect(await pendingNotes(page)).toBe(0);
    log.record('the worker uploaded the queued note on its sync');
    await context.close();
  } finally {
    await browser.close();
    await workstation?.proc.stop();
    removeRoot(root);
  }
});

test('phn_m4_note_queue_write_failure', async ({ browserName }) => {
  test.skip(browserName !== 'chromium', 'WebKit has no fake microphone that reads a file');
  const log = new TestLog('phn_m4_note_queue_write_failure', 'phone-pwa');
  const root = tempRoot('phone-pwa-note-durability');
  const wavPath = path.join(root, 'note.wav');
  fs.writeFileSync(wavPath, toneWav());
  let workstation: Awaited<ReturnType<typeof startWorkstation>> | undefined;
  const browser = await launchWithFakeMicrophone(wavPath);
  try {
    workstation = await startWorkstation(root, undefined, log, {
      AH_VOICE_TRANSCRIPTION_FIXTURE_TEXT: 'a note that survived a full quota',
      XDG_DATA_HOME: path.join(root, 'xdg-data'),
    });
    const base = workstation.restUrl;
    const context = await browser.newContext({
      ...devices['Pixel 7'],
      permissions: ['microphone'],
    });
    // The stand-in: queue writes fail as a full quota does, once the flag is set.
    await context.addInitScript(() => {
      const put = IDBObjectStore.prototype.put;
      IDBObjectStore.prototype.put = function (
        this: IDBObjectStore,
        ...args: [unknown, IDBValidKey?]
      ) {
        if ((globalThis as { __failNoteWrites?: boolean }).__failNoteWrites) {
          throw new DOMException('The quota has been exceeded.', 'QuotaExceededError');
        }
        return put.apply(this, args);
      };
    });
    const page = await context.newPage();
    page.on('pageerror', error => log.record(`pageerror: ${String(error)}`));
    await page.goto(await workstation.loginUrl());
    // Opened from a page of the app: that page goes with each note as its context.
    await page.goto(`${base}/notes/new?from=${encodeURIComponent('/tasks/42')}`, {
      waitUntil: 'domcontentloaded',
    });
    await expect(page.locator('body')).toHaveAttribute('data-hydrated', 'true', {
      timeout: 120_000,
    });
    const listed = async () =>
      (await (await page.request.get(`${base}/api/v1/voice/notes?status=all`)).json()).notes
        .length as number;

    // Control: with a working queue, a note recorded offline is Noted and queued.
    await captureReady(page);
    await context.setOffline(true);
    await recordNote(page);
    expect(await pendingNotes(page)).toBe(1);
    await expect(page.getByTestId('new-note-unsaved')).toHaveCount(0);

    // The queue write fails: not Noted; the page says it was not saved.
    await page.evaluate(() => {
      (globalThis as { __failNoteWrites?: boolean }).__failNoteWrites = true;
    });
    await page.getByTestId('new-note-record').click();
    await expect(page.getByTestId('new-note-elapsed')).toBeVisible();
    await page.waitForTimeout(1_500);
    await page.getByTestId('new-note-record').click();
    await expect(page.getByTestId('new-note-unsaved')).toContainText('QuotaExceededError');
    await expect(page.getByTestId('new-note-noted')).toHaveCount(0);
    expect(await pendingNotes(page)).toBe(1);

    // The network returns: the queued note and the one held in memory both
    // reach the hub, and the page now says Noted.
    await context.setOffline(false);
    await expect.poll(listed, { timeout: 60_000 }).toBe(2);
    await expect(page.getByTestId('new-note-noted')).toHaveText('Noted');
    await expect(page.getByTestId('new-note-unsaved')).toHaveCount(0);
    // Both carry the page in focus (Communication-Channels § Rough Notes).
    const { notes } = await (
      await page.request.get(`${base}/api/v1/voice/notes?status=all`)
    ).json();
    expect(notes.map((n: { context: string | null }) => n.context)).toEqual([
      '/tasks/42',
      '/tasks/42',
    ]);
    log.record('control queued; the unsaved note was kept in memory and uploaded');
    await context.close();
  } finally {
    await browser.close();
    await workstation?.proc.stop();
    removeRoot(root);
  }
});
