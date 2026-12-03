/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Deep research readers for Gemini and ChatGPT, against fixtures of the
 * pages observed on 2026-12-02/03 during live runs (structure and attributes
 * kept; styling, sources and most of the report text dropped).
 */

import { test, expect } from '@playwright/test';
import type { Browser, Page } from 'playwright';
import { launchTestBrowser } from './test-browser-utils.js';
import { readGeminiDeepResearch } from '../gemini/deep-research-dom.js';
import { cleanDeepResearchReport } from '../chatgpt/deep-research.js';

const PROMPT =
  'Research briefly: the history and main features of the ISO 8601 date and time format.';

const userTurn = `<user-query><div class="query-text">${PROMPT}</div></user-query>`;

/** The plan turn, with its confirmation widget and "Start research". */
const planTurn = `<model-response><div class="response-container">
  <message-content><div class="markdown">I've put together a research plan. If you need to update it in any way, let me know.</div></message-content>
  <deep-research-confirmation-widget>
    <div class="title">ISO 8601 History and Features</div>
    <div>Research Websites</div><div>(1) Trace the origins and major milestones of ISO 8601 …</div>
    <button aria-label="Edit plan">Edit plan</button>
    <button>Start research</button>
  </deep-research-confirmation-widget>
</div></model-response>`;

const runningTurn = (status: string) => `<model-response><div class="response-container">
  <message-content><div class="markdown">Great. While I'm researching, feel free to leave this chat. It might take up to 60 minutes to wrap up, and I'll let you know as soon as I'm done.</div></message-content>
  <immersive-entry-chip><div>ISO 8601 History and Features</div><div>${status}</div></immersive-entry-chip>
</div></model-response>`;

const doneTurn = `<model-response><div class="response-container">
  <message-content><div class="markdown">I've completed your research. Feel free to ask me follow-up questions or request changes.</div></message-content>
  <immersive-entry-chip><div>ISO 8601 History and Features</div><div>Dec 3, 12:47 AM</div></immersive-entry-chip>
</div></model-response>`;

const reportPanel = `<deep-research-immersive-panel>
  <div class="toolbar has-title"><h2 class="title-text gds-title-s">ISO 8601 History and Features</h2>
    <toc-menu></toc-menu><canvas-create-button></canvas-create-button>
    <gem-icon-button class="close-button"><button aria-label="Close panel"></button></gem-icon-button></div>
  <response-container><div class="response-container-content">
    <structured-content-container>
      <message-content id="extended-response-message-content"><div class="markdown">
        <h1>ISO 8601: History and Main Features</h1>
        <p>ISO 8601 is the international standard for expressing Gregorian dates, 24-hour times and UTC offsets.</p>
        <h2>History</h2><p>It was first published in 1988 to unify five earlier standards.</p>
      </div></message-content>
    </structured-content-container>
    <deep-research-source-lists><collapsible-button>Sources used in the report</collapsible-button>
      <browse-web-item>iso.org</browse-web-item></deep-research-source-lists>
    <collapsible-button class="collapsible-thinking-button">Thoughts</collapsible-button>
    <thinking-panel>Thinking about the sources …</thinking-panel>
  </div></response-container>
</deep-research-immersive-panel>`;

const geminiPage = (turns: string, extra = '', stop = false) => `<!doctype html><html><body>
<chat-window>${userTurn}${turns}</chat-window>
${extra}
${stop ? '<button aria-label="Stop response"></button>' : ''}
<button aria-label="Deselect Deep research">Deep research</button>
</body></html>`;

test.describe('Gemini Deep research reader (real Chromium)', () => {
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

  test('no run yet', async () => {
    await page.setContent(geminiPage(''));
    expect((await page.evaluate(readGeminiDeepResearch)).phase).toBe('none');
  });

  test('the proposed plan waits for "Start research"', async () => {
    await page.setContent(geminiPage(planTurn));
    const snap = await page.evaluate(readGeminiDeepResearch);
    expect(snap.phase).toBe('plan');
    expect(snap.startButton).toBe(true);
    expect(snap.report).toBe('');
  });

  test('the running turn reports its status, not a report', async () => {
    await page.setContent(geminiPage(planTurn + runningTurn('Writing your report'), '', true));
    const snap = await page.evaluate(readGeminiDeepResearch);
    expect(snap.phase).toBe('running');
    expect(snap.status).toBe('Writing your report');
    expect(snap.stopButton).toBe(true);
    expect(snap.report).toBe('');
  });

  test('a done run with the panel open yields the report body only', async () => {
    await page.setContent(geminiPage(planTurn + runningTurn('x') + doneTurn, reportPanel));
    const snap = await page.evaluate(readGeminiDeepResearch);
    expect(snap.phase).toBe('done');
    expect(snap.panelOpen).toBe(true);
    expect(snap.title).toBe('ISO 8601 History and Features');
    expect(snap.report).toContain('ISO 8601: History and Main Features');
    expect(snap.report).toContain('first published in 1988');
    expect(snap.report).not.toContain('Sources used');
    expect(snap.report).not.toContain('Thinking about');
    // The plan's "Start research" button is still on the page after the run.
    expect(snap.startButton).toBe(true);
  });

  test('the newer running wording is a running run', async () => {
    const turn = `<model-response><message-content><div class="markdown">OK, starting now. Putting your report together may take up to 60 minutes, and I'll let you know as soon as it's ready.</div></message-content></model-response>`;
    await page.setContent(geminiPage(planTurn + turn, '', true));
    expect((await page.evaluate(readGeminiDeepResearch)).phase).toBe('running');
  });

  test('a capacity refusal is reported (observed 2026-12-03)', async () => {
    const turn = `<model-response><message-content><div class="markdown">I'm sorry, I'm experiencing unusually high traffic right now and am at full capacity. Please try again later.</div></message-content></model-response>`;
    await page.setContent(geminiPage(turn));
    const snap = await page.evaluate(readGeminiDeepResearch);
    expect(snap.phase).toBe('none');
    expect(snap.refusal).toContain('at full capacity');
  });

  test('a done run with the panel closed offers the entry chip', async () => {
    await page.setContent(geminiPage(planTurn + doneTurn));
    const snap = await page.evaluate(readGeminiDeepResearch);
    expect(snap.phase).toBe('done');
    expect(snap.panelOpen).toBe(false);
    expect(snap.entryChip).toBe(true);
    expect(snap.report).toBe('');
  });
});

test.describe('ChatGPT Deep research report', () => {
  const REPORT =
    'ISO 8601: History and Main Features\n\nExecutive summary\n\n' +
    'ISO 8601 is the international standard for unambiguous representations of dates and times. '.repeat(
      4,
    );

  test('nothing is returned while the run is in progress', () => {
    expect(cleanDeepResearchReport(['Researching…\n1\n2\n3\n4\n5\n6\n', 'Deep research'])).toBe('');
    expect(cleanDeepResearchReport([])).toBe('');
  });

  test('the report follows the completion line in the same frame', () => {
    const frame = `Research completed in <1m · 9 citations · 72 searches\n\n${REPORT}`;
    expect(cleanDeepResearchReport([frame])).toBe(REPORT.trim());
  });

  test('the report in a nested frame is used when the header frame holds no report', () => {
    const header = 'Research completed in 4m · 12 citations · 140 searches';
    expect(cleanDeepResearchReport([header, REPORT])).toBe(REPORT.trim());
  });

  test('the completion line may be broken across lines', () => {
    const frame = `Research completed in <1m\n·\n9 citations\n·\n72 searches\n${REPORT}`;
    expect(cleanDeepResearchReport([frame])).toBe(REPORT.trim());
  });

  test('digit tickers inside the completion line are skipped (observed 2026-12-03)', () => {
    const ticker = '0\n1\n2\n3\n4\n5\n6\n7\n8\n9\n'.repeat(3);
    const frame = `Research completed in <1m · ${ticker}9 citations · ${ticker}72 searches\n${REPORT}`;
    expect(cleanDeepResearchReport([frame])).toBe(REPORT.trim());
  });

  test('the card title repeated by the report heading is kept once', () => {
    const frame = `Research completed in 1m · 3 citations · 9 searches\nISO 8601\nISO 8601\n${REPORT}`;
    expect(cleanDeepResearchReport([frame])).toBe(`ISO 8601\n${REPORT.trim()}`);
  });

  test('digit tickers are removed', () => {
    const frame = `Research completed in 2m · 3 citations · 9 searches\n0\n1\n2\n3\n4\n5\n6\n${REPORT}`;
    expect(cleanDeepResearchReport([frame])).toBe(REPORT.trim());
  });
});
