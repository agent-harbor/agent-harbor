#!/usr/bin/env node
// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { chromium, firefox } from 'playwright';
import { mkdir, readFile, stat, writeFile } from 'node:fs/promises';
import path from 'node:path';

function mustEnv(name) {
  const value = process.env[name];
  if (!value) {
    throw new Error(`${name} is required`);
  }
  return value;
}

function apiPath(response) {
  const url = new URL(response.url());
  return `${response.request().method()} ${url.pathname}${url.search}`;
}

function isSessionActionResponse(response, action) {
  const url = new URL(response.url());
  return (
    response.request().method() === 'POST' &&
    url.pathname.startsWith('/api/v1/sessions/') &&
    url.pathname.endsWith(`/${action}`)
  );
}

function chromiumArgs() {
  const args = [];
  if (process.platform === 'darwin') {
    args.push('--disable-remote-fonts');
  }
  if (process.env.CI) {
    args.push(
      '--no-sandbox',
      '--disable-setuid-sandbox',
      '--disable-gpu',
      '--disable-dev-shm-usage',
      '--no-zygote',
      '--disable-features=VizDisplayCompositor',
    );
  }
  if (process.env.WAYLAND_DISPLAY) {
    args.push('--ozone-platform=wayland');
  }
  return args;
}

async function saveDownload(download, destination) {
  await download.saveAs(destination);
  const metadata = await stat(destination);
  return {
    path: destination,
    bytes: metadata.size,
    suggestedFilename: download.suggestedFilename(),
  };
}

async function downloadViaButton(page, testId, destination) {
  const [download] = await Promise.all([
    page.waitForEvent('download', { timeout: 30_000 }),
    page.locator(`[data-testid="${testId}"]`).click(),
  ]);
  return saveDownload(download, destination);
}

async function selectTaskDetailsSession(page, selectedSessionId) {
  await page
    .locator('[data-testid="task-details-session-selector"]')
    .selectOption(selectedSessionId);
  await page.waitForFunction(
    expected =>
      document.querySelector('[data-testid="task-details-session-selector"]')?.value === expected,
    selectedSessionId,
  );
}

async function waitForSubmitMode(page, ariaLabel) {
  await page.waitForFunction(
    expected =>
      document.querySelector('[data-testid="submit-button"]')?.getAttribute('aria-label') ===
      expected,
    ariaLabel,
  );
}

async function waitForHydratedTaskDetails(page) {
  const toggle = page.locator('[data-testid="semantic-search-toggle"]');
  const panel = page.locator('[data-testid="semantic-search-panel"]');
  const deadline = Date.now() + 60_000;
  while (Date.now() < deadline) {
    await toggle.click().catch(() => undefined);
    if ((await panel.count()) > 0) {
      await page.locator('[data-testid="semantic-search-close"]').click();
      return;
    }
    await page.waitForTimeout(250);
  }
  throw new Error('Task Details did not hydrate within 60000ms');
}

async function fillInstructions(page, text) {
  const input = page.locator('[data-testid="instructions-input"]');
  await input.click();
  await input.fill(text);
  await input.evaluate((textarea, value) => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
    setter?.call(textarea, value);
    textarea.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        composed: true,
        data: value,
        inputType: 'insertText',
      }),
    );
  }, text);
  try {
    await page.waitForFunction(expected => {
      const textarea = document.querySelector('[data-testid="instructions-input"]');
      const button = document.querySelector('[data-testid="submit-button"]');
      return textarea?.value === expected && button != null && !button.disabled;
    }, text);
  } catch (error) {
    const state = await page.evaluate(() => {
      const textarea = document.querySelector('[data-testid="instructions-input"]');
      const button = document.querySelector('[data-testid="submit-button"]');
      return {
        value: textarea?.value ?? null,
        disabled: button?.disabled ?? null,
        ariaLabel: button?.getAttribute('aria-label') ?? null,
      };
    });
    throw new Error(`Instructions input did not become submittable: ${JSON.stringify(state)}`, {
      cause: error,
    });
  }
}

async function fillFeedbackResponse(page, text) {
  const textarea = page.locator('[data-testid="feedback-response-textarea"]');
  await textarea.fill(text);
  await textarea.evaluate((element, value) => {
    const setter = Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, 'value')?.set;
    setter?.call(element, value);
    element.dispatchEvent(
      new InputEvent('input', {
        bubbles: true,
        composed: true,
        data: value,
        inputType: 'insertText',
      }),
    );
  }, text);
  await page.waitForFunction(() => {
    const button = document.querySelector('[data-testid="feedback-response-submit"]');
    return button != null && !button.disabled;
  });
}

const evidenceDir = mustEnv('AH_M16_EVIDENCE_DIR');
const baseUrl = mustEnv('AH_M16_WEBUI_BASE_URL').replace(/\/$/, '');
const taskId = mustEnv('AH_M16_TASK_ID');
const sessionId = mustEnv('AH_M16_SESSION_ID');
const promptSessionId = process.env.AH_M16_PROMPT_SESSION_ID ?? sessionId;
const feedbackId = mustEnv('AH_M16_FEEDBACK_ID');
const feedbackQuestion = mustEnv('AH_M16_FEEDBACK_QUESTION');

await mkdir(evidenceDir, { recursive: true });

const apiResponses = [];
const consoleMessages = [];
const pageErrors = [];
let promptBody = null;
let respondBody = null;

const useFirefox = process.env.PLAYWRIGHT_USE_FIREFOX === '1';
const browserType = useFirefox ? firefox : chromium;
const launchOptions = {
  headless: process.env.PLAYWRIGHT_HEADLESS !== 'false',
};

if (useFirefox && process.env.PLAYWRIGHT_FIREFOX_EXECUTABLE) {
  launchOptions.executablePath = process.env.PLAYWRIGHT_FIREFOX_EXECUTABLE;
}
if (!useFirefox && process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE) {
  launchOptions.executablePath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  launchOptions.args = chromiumArgs();
}

const browser = await browserType.launch(launchOptions);
try {
  const context = await browser.newContext({
    acceptDownloads: true,
    viewport: { width: 1440, height: 960 },
  });
  const page = await context.newPage();
  page.on('response', response => {
    const url = response.url();
    if (url.includes('/api/v1/')) {
      apiResponses.push({ request: apiPath(response), status: response.status() });
    }
  });
  page.on('console', message => {
    if (message.type() === 'error' || message.type() === 'warning') {
      consoleMessages.push({ type: message.type(), text: message.text() });
    }
  });
  page.on('pageerror', error => {
    pageErrors.push(String(error));
  });

  await page.goto(`${baseUrl}/tasks/${taskId}`, {
    waitUntil: 'domcontentloaded',
    timeout: 60_000,
  });
  await page.locator('[data-testid="task-details"]').waitFor({ timeout: 30_000 });
  await page.locator('[data-testid="task-details-session-selector"]').waitFor();
  await page.locator('[data-testid="conversation-export-actions"]').waitFor();
  await page.locator('[data-testid="export-markdown-button"]').waitFor();
  await page.locator('[data-testid="export-html-button"]').waitFor();
  await page.locator('[data-testid="instructions-input"]').waitFor();
  await page.locator('[data-testid="submit-button"]').waitFor();
  await page.locator('[data-testid="semantic-search-toggle"]').waitFor();
  await waitForHydratedTaskDetails(page);
  await page.getByText('Feedback Required').waitFor();

  const branchSelector = page.locator('[data-testid="task-details-branch-selector"]');
  if ((await branchSelector.count()) === 0) {
    throw new Error('Task Details did not render the AgentHarborFS branch selector');
  }

  await page.screenshot({
    path: path.join(evidenceDir, 'task-details-full-surface.png'),
    fullPage: true,
  });

  await selectTaskDetailsSession(page, promptSessionId);
  await waitForSubmitMode(page, 'Submit instructions');
  await fillInstructions(page, 'M16 browser follow-up through REST');
  const [promptResponse] = await Promise.all([
    page.waitForResponse(response => isSessionActionResponse(response, 'prompt'), {
      timeout: 30_000,
    }),
    page.locator('[data-testid="submit-button"]').click(),
  ]);
  if (promptResponse.status() >= 300) {
    throw new Error(
      `Session prompt failed: ${apiPath(promptResponse)} -> ${promptResponse.status()}`,
    );
  }
  // The M16 fixture is a live session with no structured-prompt consumer, the
  // shape every REST-launched session has. `Session-Lifecycle` milestone M1
  // specifies the stable rejection for a follow-up *prompt* there, so assert
  // the JSON delivery contract rather than only the HTTP status: a 200 whose
  // body silently dropped the follow-up is exactly what this gate must catch.
  promptBody = await promptResponse.json();
  if (
    typeof promptBody.operationId !== 'string' ||
    promptBody.accepted !== false ||
    promptBody.deliveryState !== 'rejected' ||
    promptBody.stopReason !== 'structured_prompt_unavailable'
  ) {
    throw new Error(`Session prompt delivery contract broken: ${JSON.stringify(promptBody)}`);
  }

  await selectTaskDetailsSession(page, sessionId);
  const stopControl = page
    .locator('[data-testid="hero-stop-button"], [data-testid="stop-button"]')
    .first();
  await stopControl.waitFor({ timeout: 30_000 });
  const [stopResponse] = await Promise.all([
    page.waitForResponse(response => isSessionActionResponse(response, 'stop'), {
      timeout: 30_000,
    }),
    stopControl.click({ force: true }),
  ]);
  if (stopResponse.status() >= 300) {
    throw new Error(`Session stop failed: ${apiPath(stopResponse)} -> ${stopResponse.status()}`);
  }

  const markdownDownload = await downloadViaButton(
    page,
    'export-markdown-button',
    path.join(evidenceDir, 'browser-session-export.md'),
  );
  const markdown = await readFile(markdownDownload.path, 'utf8');
  if (!markdown.includes('M16 final surface')) {
    throw new Error('Markdown export did not include the scripted M16 session evidence');
  }

  const htmlDownload = await downloadViaButton(
    page,
    'export-html-button',
    path.join(evidenceDir, 'browser-session-export.html'),
  );
  const html = await readFile(htmlDownload.path, 'utf8');
  if (!html.toLowerCase().includes('<html') || !html.includes('M16 final surface')) {
    throw new Error('HTML export did not include the scripted M16 session evidence');
  }

  if (
    !(await page
      .getByText(feedbackQuestion)
      .isVisible()
      .catch(() => false))
  ) {
    await page.getByText('Feedback Required').click();
  }
  await page.getByRole('heading', { name: 'Pending Feedback' }).waitFor();
  await page.getByText(feedbackQuestion).waitFor();
  await fillFeedbackResponse(page, 'Browser confirmed the full REST-backed surface.');
  const [respondResponse] = await Promise.all([
    page.waitForResponse(
      response =>
        response.url().includes(`/api/v1/tasks/${taskId}/feedback/${feedbackId}/respond`) &&
        response.request().method() === 'POST',
      { timeout: 30_000 },
    ),
    page.locator('[data-testid="feedback-response-submit"]').click(),
  ]);
  if (respondResponse.status() >= 300) {
    throw new Error(
      `Feedback respond failed: ${apiPath(respondResponse)} -> ${respondResponse.status()}: ` +
        `${await respondResponse.text()}`,
    );
  }
  // The same live session *must* be able to receive the feedback answer:
  // `specs/REST-Service/API.md` finalizes a session-bound answer in the
  // durable operation's own transaction and reports `answered` only once that
  // operation reached `delivered`.
  respondBody = await respondResponse.json();
  if (respondBody.status !== 'answered' || respondBody.delivery_operation_state !== 'delivered') {
    throw new Error(`Feedback respond delivery contract broken: ${JSON.stringify(respondBody)}`);
  }

  await page.reload({ waitUntil: 'domcontentloaded' });
  await page.locator('[data-testid="task-details"]').waitFor({ timeout: 30_000 });
  if ((await page.getByText('Feedback Required').count()) !== 0) {
    throw new Error('Pending feedback badge remained visible after feedback completion');
  }

  const evidence = {
    taskId,
    sessionId,
    promptSessionId,
    feedbackId,
    downloads: {
      markdown: markdownDownload,
      html: htmlDownload,
    },
    delivery: {
      prompt: promptBody,
      feedbackRespond: respondBody,
    },
    apiResponses,
    consoleMessages,
    pageErrors,
  };
  await writeFile(
    path.join(evidenceDir, 'browser-evidence.json'),
    `${JSON.stringify(evidence, null, 2)}\n`,
  );
} finally {
  await browser.close();
}
