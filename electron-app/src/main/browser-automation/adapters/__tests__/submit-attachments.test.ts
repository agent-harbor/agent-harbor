/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * `submitPrompt` with `attachments` (`ah ask --upload`; Proposed in
 * specs/CLI/ai-workflow.md § "Planned Changes: Real File Attachments and
 * Truthful Timeouts for `ah ask`") attaches each file unchanged, confirms it
 * shows before sending, and reports what it attached. It fails loudly, with
 * nothing sent, when the page has no way to attach or does not show a file.
 *
 * The three delivery shapes the amendment exists for are covered on both
 * adapters: N separate files, and a zip as one binary attachment. (One packed
 * text file is the N = 1 case.) Each test checks the bytes the page received
 * against the bytes on disk by SHA-256, so a re-encoded or truncated upload
 * fails.
 *
 * Real headless Chromium against synthetic pages: the ChatGPT conversation
 * fixture of `chatgpt-answer-dom-fixtures.ts` with its file input enabled, and
 * an inline Gemini page with a drop zone and an "Upload & tools" menu. They
 * stand in for the live services, which a unit test must not contact; whether
 * the live composers accept files this way is for a live run to settle. The
 * adapter code under test is not mocked.
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { createHash } from 'node:crypto';
import { mkdtempSync, writeFileSync, readFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { launchTestBrowser } from './test-browser-utils.js';
import { ChatGptAdapter } from '../chatgpt/index.js';
import { GeminiAdapter } from '../gemini/index.js';
import { checkAttachedQuestionLength } from '../attachments.js';
import type {
  AttachedFileInfo,
  AttachmentSpec,
  ChatStreamEvent,
  DeliveryRecord,
} from '../types.js';
import {
  interactiveChatPage,
  type InteractiveChatPageOptions,
} from './chatgpt-answer-dom-fixtures.js';

interface Outcome {
  events: ChatStreamEvent[];
  thrown?: { code?: string; message: string };
}

async function collect(generator: AsyncGenerator<ChatStreamEvent>): Promise<Outcome> {
  const events: ChatStreamEvent[] = [];
  try {
    for await (const event of generator) events.push(event);
    return { events };
  } catch (error) {
    const e = error as { code?: string; message?: string };
    return { events, thrown: { code: e.code, message: String(e.message ?? error) } };
  }
}

function completed(
  outcome: Outcome,
): (ChatStreamEvent & { attachments?: AttachedFileInfo[] }) | undefined {
  return outcome.events.find(e => e.event === 'completed') as
    | (ChatStreamEvent & { attachments?: AttachedFileInfo[] })
    | undefined;
}

/** What the test expects reported for a file on disk. */
function described(spec: AttachmentSpec): AttachedFileInfo {
  const data = readFileSync(spec.path);
  return {
    name: spec.name,
    bytes: data.length,
    sha256: createHash('sha256').update(data).digest('hex'),
  };
}

/** Files for the shapes under test, written once to a fresh directory. */
function makeFiles(): { separate: AttachmentSpec[]; zip: AttachmentSpec } {
  const dir = mkdtempSync(join(tmpdir(), 'submit-attachments-'));
  const write = (name: string, data: Buffer | string): AttachmentSpec => {
    const path = join(dir, name);
    writeFileSync(path, data);
    return { path, name };
  };
  const separate = [
    write('overview.md', '# Overview\n\nThe first file.\n'),
    write('details.md', '## Details\n\n' + 'Line of detail.\n'.repeat(200)),
    write('data.json', JSON.stringify({ key: 'value', list: [1, 2, 3] })),
  ];
  // A zip local-file signature followed by bytes that are not valid UTF-8, so
  // any text re-encoding on the way changes the digest.
  const binary = Buffer.alloc(4096);
  for (let i = 0; i < binary.length; i++) binary[i] = (i * 37 + 11) % 256;
  Buffer.from('PK\x03\x04', 'latin1').copy(binary, 0);
  return { separate, zip: write('bundle.zip', binary) };
}

const QUESTION = 'Review the attached files and list every inconsistency.';

/** What a delivery record says about `text`: code points and UTF-8 SHA-256. */
function digest(text: string): { chars: number; sha256: string } {
  return {
    chars: [...text].length,
    sha256: createHash('sha256').update(text, 'utf8').digest('hex'),
  };
}

/** A prompt long enough that the adapters send its body as an attachment. */
const LEAD = 'Review the document below.';
const LONG_BODY = 'Spec text line.\n'.repeat(1000);
const LONG_PROMPT = `${LEAD}\n\n${LONG_BODY}`;
const CHATGPT_ORIGIN = 'https://chatgpt.test';
const GEMINI_ORIGIN = 'https://gemini.test';

async function openChatGpt(
  page: Page,
  options: Partial<InteractiveChatPageOptions>,
): Promise<void> {
  const html = interactiveChatPage({ answerHtml: '<p><span>Reviewed.</span></p>', ...options });
  await page.route(`${CHATGPT_ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${CHATGPT_ORIGIN}/c/fixture`);
}

/**
 * A Gemini composer: a drop zone (`xap-uploader-dropzone`) whose drop handler
 * reads `dataTransfer.files`, or, with `dropZone: false`, only an
 * "Upload & tools" button whose menu reveals a hidden `<input type=file>`.
 * Each received file shows as a chip with its name unless it is in
 * `hidden`, and is recorded on `window.__files`; sending records
 * `window.__sent`.
 */
function geminiPage(options: {
  dropZone: boolean;
  hidden?: string[];
  /** Also offer the "Upload & tools" menu next to the drop zone. */
  tools?: boolean;
  /** The drop zone takes only the first file of a drop (a partial drop). */
  dropFirstOnly?: boolean;
}): string {
  return `<!doctype html><html><body>
<div id="messages"></div>
${options.dropZone ? '<xap-uploader-dropzone id="dz" style="display:block">' : '<div>'}
  <div id="chips"></div>
  <div contenteditable="true" role="textbox" aria-label="Enter a prompt here" class="ql-editor" id="prompt"></div>
${options.dropZone ? '</xap-uploader-dropzone>' : '</div>'}
${options.dropZone && !options.tools ? '' : '<button aria-label="Upload & tools" id="tools">+</button><div id="menu"></div>'}
<button aria-label="Send message" id="send">Send</button>
<button aria-label="Stop response" data-testid="stop-button" id="stop" style="display:none">Stop</button>
<script>
(() => {
  const HIDDEN = ${JSON.stringify(options.hidden ?? [])};
  const DROP_FIRST_ONLY = ${JSON.stringify(options.dropFirstOnly === true)};
  window.__files = [];
  const hex = b => Array.from(new Uint8Array(b)).map(x => x.toString(16).padStart(2, '0')).join('');
  const receive = async list => {
    for (const file of Array.from(list)) {
      const digest = await crypto.subtle.digest('SHA-256', await file.arrayBuffer());
      window.__files.push({ name: file.name, size: file.size, sha256: hex(digest) });
      if (HIDDEN.includes(file.name)) continue;
      const chip = document.createElement('uploader-file-preview');
      const label = document.createElement('span');
      label.textContent = file.name;
      chip.appendChild(label);
      document.getElementById('chips').appendChild(chip);
    }
  };
  const dz = document.getElementById('dz');
  if (dz) {
    dz.addEventListener('dragover', e => e.preventDefault());
    dz.addEventListener('drop', e => {
      e.preventDefault();
      const dropped = Array.from(e.dataTransfer.files);
      receive(DROP_FIRST_ONLY ? dropped.slice(0, 1) : dropped);
    });
  }
  const tools = document.getElementById('tools');
  if (tools) {
    tools.addEventListener('click', () => {
      const menu = document.getElementById('menu');
      menu.innerHTML = '<div role="menuitem" id="upload-item">Upload files</div>';
      document.getElementById('upload-item').addEventListener('click', () => {
        if (document.querySelector('input[type=file]')) return;
        const input = document.createElement('input');
        input.type = 'file';
        input.multiple = true;
        input.style.display = 'none';
        input.addEventListener('change', () => receive(input.files));
        document.body.appendChild(input);
      });
    });
  }
  const messages = document.getElementById('messages');
  const prompt = document.getElementById('prompt');
  document.getElementById('send').addEventListener('click', () => {
    const text = (prompt.innerText || prompt.textContent || '').trim();
    if (!text) return;
    window.__sent = { prompt: text, files: window.__files.map(f => f.name) };
    const user = document.createElement('div');
    user.className = 'message';
    user.setAttribute('data-message-role', 'user');
    user.textContent = text;
    messages.appendChild(user);
    prompt.textContent = '';
    const model = document.createElement('div');
    model.className = 'message';
    model.setAttribute('data-message-role', 'model');
    messages.appendChild(model);
    setTimeout(() => { model.textContent = 'Reviewed.'; }, 300);
  });
})();
</script></body></html>`;
}

async function openGemini(page: Page, options: Parameters<typeof geminiPage>[0]): Promise<void> {
  const html = geminiPage(options);
  await page.route(`${GEMINI_ORIGIN}/**`, route =>
    route.fulfill({ status: 200, contentType: 'text/html; charset=utf-8', body: html }),
  );
  await page.goto(`${GEMINI_ORIGIN}/app`);
}

type Received = { name: string; size: number; sha256: string };

async function received(page: Page): Promise<Received[]> {
  return page.evaluate(() => (window as unknown as { __files: Received[] }).__files);
}

async function sent(page: Page): Promise<{ prompt: string; files: string[] } | undefined> {
  return page.evaluate(
    () => (window as unknown as { __sent?: { prompt: string; files: string[] } }).__sent,
  );
}

function asReceived(info: AttachedFileInfo[]): Received[] {
  return info.map(i => ({ name: i.name, size: i.bytes, sha256: i.sha256 }));
}

const files = makeFiles();

test.describe('submitPrompt attaches real files', () => {
  let browser: Browser;
  let page: Page;

  test.beforeAll(async () => {
    browser = await launchTestBrowser();
  });
  test.beforeEach(async () => {
    page = await browser.newPage();
  });
  test.afterEach(async () => {
    await page?.close();
  });
  test.afterAll(async () => {
    await browser?.close();
  });

  test('ChatGPT: three separate files are attached unchanged, then the question is sent', async () => {
    test.setTimeout(90000);
    await openChatGpt(page, { fileInput: 'multiple' });
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = files.separate.map(described);
    expect(deliveries).toEqual([{ attachments: expected, message: digest(QUESTION) }]);
    expect(completed(outcome)?.attachments).toEqual(expected);
    expect(await received(page)).toEqual(asReceived(expected));
    expect(await sent(page)).toEqual({
      prompt: QUESTION,
      attached: 0,
      files: files.separate.map(f => f.name),
    });
  });

  test('ChatGPT: a zip is attached as one binary file through a single-file input', async () => {
    test.setTimeout(90000);
    await openChatGpt(page, { fileInput: 'single' });
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: [files.zip],
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = [described(files.zip)];
    expect(completed(outcome)?.attachments).toEqual(expected);
    expect(await received(page)).toEqual(asReceived(expected));
  });

  test('ChatGPT: an attachment the page does not show fails the submit and nothing is sent', async () => {
    test.setTimeout(60000);
    await openChatGpt(page, { fileInput: 'multiple', hiddenFileNames: ['details.md'] });
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
        attachConfirmTimeoutMs: 2000,
      }),
    );
    expect(outcome.thrown?.code).toBe('ServiceError');
    expect(outcome.thrown?.message).toContain('"details.md"');
    expect(outcome.thrown?.message).not.toContain('"overview.md"');
    expect(completed(outcome)).toBeUndefined();
    expect(await sent(page)).toBeUndefined();
  });

  test('ChatGPT: a file that changed after it was inspected is refused before anything is attached', async () => {
    test.setTimeout(60000);
    await openChatGpt(page, { fileInput: 'multiple' });
    const changed = { ...described(files.separate[1]), ...files.separate[1] };
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: [
          { ...files.separate[0], ...described(files.separate[0]) },
          { ...changed, sha256: '0'.repeat(64) },
        ],
      }),
    );
    expect(outcome.thrown?.message).toContain('changed since it was inspected');
    expect(await received(page)).toEqual([]);
    expect(await sent(page)).toBeUndefined();
  });

  test('ChatGPT: a composer with no file input fails the submit and nothing is sent', async () => {
    test.setTimeout(60000);
    await openChatGpt(page, {});
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: [files.zip],
      }),
    );
    expect(outcome.thrown?.code).toBe('ElementNotFound');
    expect(await sent(page)).toBeUndefined();
  });

  test('ChatGPT: a question too long to type next to attachments is refused before attaching', async () => {
    await openChatGpt(page, { fileInput: 'multiple' });
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), 'q'.repeat(12001), {
        timeout: 30000,
        attachments: files.separate,
      }),
    );
    expect(outcome.thrown?.message).toContain('at most 12000 characters');
    expect(await received(page)).toEqual([]);
  });

  test('the question limit next to attachments counts code points, as ah ask does', () => {
    // 6,001 emoji are 12,002 UTF-16 units but 6,001 code points: within the
    // 12,000 limit, as \`ah ask\` counts it.
    expect(() => checkAttachedQuestionLength('\u{1F600}'.repeat(6001), 12000)).not.toThrow();
    expect(() => checkAttachedQuestionLength('\u{1F600}'.repeat(12000), 12000)).not.toThrow();
    expect(() => checkAttachedQuestionLength('\u{1F600}'.repeat(12001), 12000)).toThrow(
      'it is 12001',
    );
  });

  test('Gemini: three separate files are dropped unchanged, then the question is sent', async () => {
    test.setTimeout(90000);
    await openGemini(page, { dropZone: true });
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = files.separate.map(described);
    expect(deliveries).toEqual([{ attachments: expected, message: digest(QUESTION) }]);
    expect(completed(outcome)?.attachments).toEqual(expected);
    expect(await received(page)).toEqual(asReceived(expected));
    expect(await sent(page)).toEqual({ prompt: QUESTION, files: files.separate.map(f => f.name) });
  });

  test('Gemini: a zip is dropped as one binary file with its bytes intact', async () => {
    test.setTimeout(90000);
    await openGemini(page, { dropZone: true });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: [files.zip],
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = [described(files.zip)];
    expect(completed(outcome)?.attachments).toEqual(expected);
    expect(await received(page)).toEqual(asReceived(expected));
  });

  test('Gemini: without a drop zone the files go through the Upload & tools menu', async () => {
    test.setTimeout(90000);
    await openGemini(page, { dropZone: false });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = files.separate.map(described);
    expect(completed(outcome)?.attachments).toEqual(expected);
    // Each file is received exactly once: the fallback does not attach twice.
    expect(await received(page)).toEqual(asReceived(expected));
  });

  test('Gemini: after a partial drop the menu attaches only the files still missing', async () => {
    test.setTimeout(90000);
    await openGemini(page, { dropZone: true, tools: true, dropFirstOnly: true });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    const expected = files.separate.map(described);
    // Each file reached the page exactly once, the first by the drop and the
    // rest through the menu.
    expect(await received(page)).toEqual(asReceived(expected));
    expect(completed(outcome)?.attachments).toEqual(expected);
  });

  test('Gemini: an attachment the page does not show fails the submit and nothing is sent', async () => {
    test.setTimeout(60000);
    await openGemini(page, { dropZone: true, hidden: ['data.json'] });
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), QUESTION, {
        timeout: 30000,
        attachments: files.separate,
        attachConfirmTimeoutMs: 2000,
      }),
    );
    expect(outcome.thrown?.code).toBe('ServiceError');
    expect(outcome.thrown?.message).toContain('"data.json"');
    expect(completed(outcome)).toBeUndefined();
    expect(await sent(page)).toBeUndefined();
  });
  test('ChatGPT: a long prompt reports its pasted body and the typed message', async () => {
    test.setTimeout(90000);
    await openChatGpt(page, {});
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new ChatGptAdapter().submitPrompt(page.mainFrame(), LONG_PROMPT, {
        timeout: 30000,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    expect(deliveries).toEqual([
      { attachments: [], message: digest(LEAD), body: { as: 'pasted', ...digest(LONG_BODY) } },
    ]);
  });

  test('Gemini: a long prompt reports its review.md body and the typed message', async () => {
    test.setTimeout(90000);
    await openGemini(page, { dropZone: true });
    const deliveries: DeliveryRecord[] = [];
    const outcome = await collect(
      new GeminiAdapter().submitPrompt(page.mainFrame(), LONG_PROMPT, {
        timeout: 30000,
        onDelivery: record => deliveries.push(record),
      }),
    );
    expect(outcome.thrown).toBeUndefined();
    expect(deliveries).toEqual([
      { attachments: [], message: digest(LEAD), body: { as: 'review.md', ...digest(LONG_BODY) } },
    ]);
    expect((await received(page)).map(f => f.sha256)).toEqual([digest(LONG_BODY).sha256]);
  });
});
