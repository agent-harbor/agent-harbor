/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { expect, test, type Download, type Page, type TestInfo } from '@playwright/test';
import { readFile } from 'node:fs/promises';
import { MockServerClient, TestContext, getMockApiBaseUrl } from '../test-helpers/mock-server';

const taskId = 'task-rest-m5-export';
const leafSessionId = 'completed-export-leaf-session';

async function saveDownload(download: Download, testInfo: TestInfo) {
  const path = testInfo.outputPath(download.suggestedFilename());
  await download.saveAs(path);
  return readFile(path);
}

/** Opens the Share popup, whose Download section holds the downloads. */
async function openShareDownloads(page: Page) {
  if (await page.getByTestId('share-downloads').isVisible()) return;
  await page.getByTestId('task-details-header').getByTestId('share-button').click();
  await page.getByTestId('share-downloads').waitFor();
}

async function downloadConversation(page: Page, testId: string, format: string) {
  const responsePromise = page.waitForResponse(response => {
    const url = response.url();
    return url.includes(`/api/v1/sessions/${leafSessionId}/conversation`) && url.includes(format);
  });
  const downloadPromise = page.waitForEvent('download');
  // The downloads are the Share popup's Download section (operator, 2026-11-19).
  await openShareDownloads(page);
  await page.getByTestId(testId).click();
  const [response, download] = await Promise.all([responsePromise, downloadPromise]);
  return { response, download };
}

test.describe('Complete REST M5 Conversation Export Downloads', () => {
  test('e2e_complete_rest_m5_conversation_export_downloads', async ({ page }, testInfo) => {
    const mockServer = new MockServerClient();
    const context = mockServer.createTestContext('complete-rest-m5-conversation-export-downloads');
    const defaultContext = new TestContext(getMockApiBaseUrl(), 'default');
    let pdfExport = false;
    const rawExportContentTypes: Record<string, string | undefined> = {};

    const completedSession = {
      id: leafSessionId,
      status: 'completed',
      prompt: 'Complete REST M5 export journey',
      startedAt: '2026-05-13T10:00:00Z',
      endedAt: '2026-05-13T10:08:00Z',
      vcs: { repo_url: 'https://github.com/acme/project', branch: 'rest-m5' },
      recent_events: [
        {
          type: 'user_input',
          sessionId: leafSessionId,
          ts: '2026-05-13T10:01:00Z',
          content: 'Please export the task details conversation.',
        },
        {
          type: 'tool_execution',
          sessionId: leafSessionId,
          ts: '2026-05-13T10:02:00Z',
          tool_name: 'bash',
          tool_args: { command: 'just test-rust-single test_conversation_export_html_snapshot' },
          tool_status: 'completed',
          tool_output: 'test_conversation_export_html_snapshot passed',
        },
        {
          type: 'file_edit',
          sessionId: leafSessionId,
          ts: '2026-05-13T10:03:00Z',
          file_path: 'crates/ah-rest-server/src/conversation_export.rs',
          lines_added: 42,
          lines_removed: 3,
        },
      ],
    };

    await context.setSessionsState([completedSession]);
    await defaultContext.setSessionsState([completedSession]);

    await page.route('**/api/v1/platform/capabilities**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          mode: 'local',
          auth: false,
          billing: false,
          teams: false,
          managedExecutors: false,
          pdfExport,
        }),
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/sessions`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: 1,
          sessions: [
            {
              id: leafSessionId,
              role: 'implementation',
              status: 'completed',
              started_at: '2026-05-13T10:00:00Z',
              ended_at: '2026-05-13T10:08:00Z',
            },
          ],
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          ...completedSession,
          createdAt: '2026-05-13T10:00:00Z',
          runtime: { type: 'local' },
          agent: { type: 'claude-code', version: 'latest' },
          links: {
            self: `/api/v1/sessions/${leafSessionId}`,
            events: `/api/v1/sessions/${leafSessionId}/events`,
            logs: `/api/v1/sessions/${leafSessionId}/logs`,
          },
        }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/events`, async route => {
      await route.fulfill({
        status: 200,
        headers: { 'Content-Type': 'text/event-stream' },
        body: '',
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/feedback?**`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          task_id: taskId,
          total: 1,
          items: [
            {
              id: 'feedback-export-approval',
              task_id: taskId,
              type: 'confirmation',
              question: 'Approve export output?',
              status: 'answered',
              created_at: '2026-05-13T10:04:00Z',
              links: {},
            },
          ],
        }),
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/diff`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({
          taskId,
          workspacePath: '/tmp/rest-m5-export',
          diff:
            'diff --git a/crates/ah-rest-server/src/conversation_export.rs b/crates/ah-rest-server/src/conversation_export.rs\n' +
            '@@ -1,2 +1,4 @@\n-old\n+new html renderer\n',
          stat: ' crates/ah-rest-server/src/conversation_export.rs | 45 ++++++++++++++++++++---',
        }),
      });
    });

    await page.route(`**/api/v1/tasks/${taskId}/milestones`, async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ taskId, milestones: [], files: [] }),
      });
    });

    await page.route('**/api/v1/semantic-search/status?**', async route => {
      await route.fulfill({
        status: 200,
        contentType: 'application/json',
        body: JSON.stringify({ exists: false }),
      });
    });

    await page.route(`**/api/v1/sessions/${leafSessionId}/conversation?**`, async route => {
      const request = route.request();
      const url = new URL(request.url());
      const format = url.searchParams.get('format') ?? 'markdown';
      rawExportContentTypes[format] = request.headers()['content-type'];

      if (format === 'markdown') {
        await route.fulfill({
          status: 200,
          contentType: 'application/json',
          body: JSON.stringify({
            format: 'markdown',
            session_id: leafSessionId,
            content:
              '# Session: Complete REST M5 export journey\n\n' +
              '## User\n\nPlease export the task details conversation.\n\n' +
              '## Tool: bash\n\n```text\njust test-rust-single test_conversation_export_html_snapshot\n```\n\n' +
              '## File Edit: crates/ah-rest-server/src/conversation_export.rs\n\n+42 -3 lines\n\n' +
              '## Feedback\n\nApprove export output? answered\n',
          }),
        });
        return;
      }

      if (format === 'html') {
        await route.fulfill({
          status: 200,
          headers: {
            'Content-Type': 'text/html; charset=utf-8',
            'Content-Disposition': `attachment; filename="session-${leafSessionId}.html"`,
            'X-Ah-Session-Id': leafSessionId,
            'X-Ah-Export-Format': 'html',
          },
          body:
            '<!doctype html><html><body style="margin:0;background:#f8fafc;">' +
            '<main data-export="conversation" style="max-width:920px;">' +
            '<section data-role="user" style="background:#ffffff;">Please export the task details conversation.</section>' +
            '<section data-role="tool-use" style="background:#ffffff;">bash</section>' +
            '<section data-role="file-edit" style="background:#ffffff;">conversation_export.rs</section>' +
            '<section data-role="feedback" style="background:#ffffff;">Approve export output? answered</section>' +
            '</main>' +
            '</body></html>',
        });
        return;
      }

      await route.fulfill({
        status: 200,
        headers: {
          'Content-Type': 'application/pdf',
          'Content-Disposition': `attachment; filename="session-${leafSessionId}.pdf"`,
          'X-Ah-Session-Id': leafSessionId,
          'X-Ah-Export-Format': 'pdf',
        },
        body: Buffer.from('%PDF-1.4\n% Complete REST M5 fake PDF\n'),
      });
    });

    try {
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="share-button"]');
      await openShareDownloads(page);
      await expect(page.getByTestId('export-markdown-button')).toBeVisible();
      await expect(page.getByTestId('export-html-button')).toBeVisible();
      await expect(page.getByTestId('export-pdf-button')).toHaveCount(0);

      pdfExport = true;
      await context.gotoWithMockData(page, `/tasks/${taskId}`, '[data-testid="share-button"]');
      await openShareDownloads(page);
      await expect(page.getByTestId('export-pdf-button')).toBeVisible();

      const markdown = await downloadConversation(page, 'export-markdown-button', 'markdown');
      expect(markdown.response.headers()['content-type']).toContain('application/json');
      expect(markdown.download.suggestedFilename()).toBe(`session-${leafSessionId}.md`);
      const markdownContent = (await saveDownload(markdown.download, testInfo)).toString('utf8');
      expect(markdownContent).toContain('## Tool: bash');
      expect(markdownContent).toContain('## File Edit:');
      expect(markdownContent).toContain('## Feedback');
      expect(markdownContent.trim().startsWith('{')).toBe(false);

      const html = await downloadConversation(page, 'export-html-button', 'html');
      expect(html.response.headers()['content-type']).toBe('text/html; charset=utf-8');
      expect(html.response.headers()['content-disposition']).toBe(
        `attachment; filename="session-${leafSessionId}.html"`,
      );
      expect(html.response.headers()['x-ah-session-id']).toBe(leafSessionId);
      expect(html.response.headers()['x-ah-export-format']).toBe('html');
      expect(html.download.suggestedFilename()).toBe(`session-${leafSessionId}.html`);
      const htmlContent = (await saveDownload(html.download, testInfo)).toString('utf8');
      expect(htmlContent).toContain('<!doctype html>');
      expect(htmlContent).toContain('data-export="conversation"');
      expect(htmlContent).toContain('style="background:#ffffff;"');
      expect(htmlContent).toContain('data-role="tool-use"');
      expect(htmlContent).toContain('data-role="file-edit"');
      expect(htmlContent).toContain('data-role="feedback"');
      expect(htmlContent.trim().startsWith('{')).toBe(false);

      const pdf = await downloadConversation(page, 'export-pdf-button', 'pdf');
      expect(pdf.response.headers()['content-type']).toBe('application/pdf');
      expect(pdf.response.headers()['content-disposition']).toBe(
        `attachment; filename="session-${leafSessionId}.pdf"`,
      );
      expect(pdf.response.headers()['x-ah-session-id']).toBe(leafSessionId);
      expect(pdf.response.headers()['x-ah-export-format']).toBe('pdf');
      expect(pdf.download.suggestedFilename()).toBe(`session-${leafSessionId}.pdf`);
      const pdfContent = await saveDownload(pdf.download, testInfo);
      expect(pdfContent.subarray(0, 4).toString('utf8')).toBe('%PDF');
      expect(pdfContent.subarray(0, 1).toString('utf8')).not.toBe('{');

      expect(rawExportContentTypes.html).toBeUndefined();
      expect(rawExportContentTypes.pdf).toBeUndefined();
    } finally {
      await context.cleanup();
      await defaultContext.cleanup();
    }
  });
});
