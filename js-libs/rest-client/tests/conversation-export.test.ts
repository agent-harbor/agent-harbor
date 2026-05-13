/**
 * Copyright 2025 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';

describe('conversation export downloads', () => {
  it('keeps markdown on the legacy JSON envelope path', async () => {
    const fetchMock = vi.fn(async () => {
      return new Response(
        JSON.stringify({
          format: 'markdown',
          content: '# Export\n\nMarkdown body',
          session_id: 'session-md',
        }),
        { status: 200, headers: { 'Content-Type': 'application/json' } },
      );
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const document = await client.exportConversationDocument('session-md', 'markdown');

    expect(await document.blob.text()).toBe('# Export\n\nMarkdown body');
    expect(document.contentType).toBe('text/markdown; charset=utf-8');
    expect(document.filename).toBe('session-session-md.md');
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/sessions/session-md/conversation?format=markdown',
      expect.objectContaining({
        headers: expect.objectContaining({ 'Content-Type': 'application/json' }),
      }),
    );
  });

  it('downloads raw HTML without JSON parsing', async () => {
    const html = '<!doctype html><section data-role="user">raw html</section>';
    const fetchMock = vi.fn(async () => {
      return new Response(html, {
        status: 200,
        headers: {
          'Content-Type': 'text/html; charset=utf-8',
          'Content-Disposition': 'attachment; filename="session-session-html.html"',
          'X-Ah-Session-Id': 'session-html',
          'X-Ah-Export-Format': 'html',
        },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const document = await client.exportConversationDocument('session-html', 'html');

    expect(await document.blob.text()).toBe(html);
    expect(document.contentType).toBe('text/html; charset=utf-8');
    expect(document.filename).toBe('session-session-html.html');
    expect(document.sessionId).toBe('session-html');
    expect(document.format).toBe('html');
    expect(fetchMock).toHaveBeenCalledWith(
      'http://localhost:8080/api/v1/sessions/session-html/conversation?format=html',
      expect.objectContaining({
        headers: expect.not.objectContaining({ 'Content-Type': 'application/json' }),
      }),
    );
  });

  it('downloads raw PDF without JSON parsing', async () => {
    const pdf = new Uint8Array([0x25, 0x50, 0x44, 0x46]);
    const fetchMock = vi.fn(async () => {
      return new Response(pdf, {
        status: 200,
        headers: {
          'Content-Type': 'application/pdf',
          'Content-Disposition': 'attachment; filename="session-session-pdf.pdf"',
          'X-Ah-Session-Id': 'session-pdf',
          'X-Ah-Export-Format': 'pdf',
        },
      });
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    const document = await client.exportConversationDocument('session-pdf', 'pdf');

    expect(new Uint8Array(await document.blob.arrayBuffer())).toEqual(pdf);
    expect(document.contentType).toBe('application/pdf');
    expect(document.filename).toBe('session-session-pdf.pdf');
    expect(document.sessionId).toBe('session-pdf');
    expect(document.format).toBe('pdf');
  });
});
