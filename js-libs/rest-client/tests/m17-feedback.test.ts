/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 */

import { describe, expect, it, vi } from 'vitest';
import { ApiClient } from '../src/client.js';
import type {
  CreateFeedbackResponse,
  FeedbackContentListResponse,
  FeedbackContentPutResponse,
  FeedbackResponseItem,
  RespondToFeedbackResponse,
} from '../src/types.js';

describe('test_rest_client_m17_feedback_wrappers', () => {
  it('encodes rich feedback CRUD, content, and helper endpoints', async () => {
    const created: CreateFeedbackResponse = {
      id: 'fb-1',
      taskId: 'task-1',
      status: 'pending',
      links: {
        self: '/api/v1/tasks/task-1/feedback/fb-1',
        respond: '/api/v1/tasks/task-1/feedback/fb-1/respond',
        content: '/api/v1/tasks/task-1/feedback/fb-1/content/',
      },
    };
    const item: FeedbackResponseItem = {
      id: 'fb-1',
      taskId: 'task-1',
      sessionId: 'session-1',
      type: 'custom_form',
      question: 'Deploy?',
      attachments: [{ type: 'image', src: 'assets/preview.png', width: 64, height: 64 }],
      context: { release: 'm17' },
      contentDir: 'custom-form',
      status: 'pending',
      createdAt: '2026-05-14T12:00:00Z',
      updatedAt: '2026-05-14T12:00:00Z',
      timeout: '30m',
      expiresAt: '2026-05-14T12:30:00Z',
      links: created.links,
    };
    const contentList: FeedbackContentListResponse = {
      feedbackId: 'fb-1',
      taskId: 'task-1',
      items: [
        {
          path: 'index.html',
          sizeBytes: 12,
          contentType: 'text/html; charset=utf-8',
          etag: 'W/"12-1"',
        },
      ],
      total: 1,
      totalSizeBytes: 12,
    };
    const putResponse: FeedbackContentPutResponse = {
      file: contentList.items[0]!,
    };
    const respondResponse: RespondToFeedbackResponse = {
      id: 'fb-1',
      taskId: 'task-1',
      status: 'answered',
      message: 'Feedback response recorded successfully',
      response: { deploy: true },
    };

    const fetchMock = vi.fn(async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = typeof input === 'string' ? input : input.toString();
      if (url.endsWith('/tasks/task-1/feedback') && init?.method === 'POST') {
        expect(JSON.parse(String(init.body))).toMatchObject({
          type: 'custom_form',
          question: 'Deploy?',
          sessionId: 'session-1',
          attachments: [{ type: 'image', src: 'assets/preview.png' }],
          context: { release: 'm17' },
          timeout: '30m',
        });
        return new Response(JSON.stringify(created), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (
        url.endsWith('/tasks/task-1/feedback?status=pending&type=custom_form&sessionId=session-1')
      ) {
        return new Response(JSON.stringify({ taskId: 'task-1', items: [item], total: 1 }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/tasks/task-1/feedback/fb-1') && init?.method === undefined) {
        return new Response(JSON.stringify(item), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/tasks/task-1/feedback/fb-1/respond')) {
        expect(init?.method).toBe('POST');
        expect(JSON.parse(String(init?.body))).toEqual({
          response: { deploy: true },
          comment: 'approved',
        });
        return new Response(JSON.stringify(respondResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/tasks/task-1/feedback/fb-1/content') && init?.method === undefined) {
        expect(init?.headers).toMatchObject({ Accept: 'application/json' });
        return new Response(JSON.stringify(contentList), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (
        url.endsWith('/tasks/task-1/feedback/fb-1/content/assets/preview.png') &&
        init?.method === 'PUT'
      ) {
        expect(init.headers).toMatchObject({ 'Content-Type': 'image/png' });
        return new Response(JSON.stringify(putResponse), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (
        url.endsWith('/tasks/task-1/feedback/fb-1/content/assets/preview.png') &&
        init?.method === undefined
      ) {
        return new Response(new Uint8Array([1, 2, 3]), {
          status: 200,
          headers: { 'Content-Type': 'image/png' },
        });
      }
      if (
        url.endsWith('/tasks/task-1/feedback/fb-1/content/assets/preview.png') &&
        init?.method === 'DELETE'
      ) {
        return new Response(null, { status: 204 });
      }
      if (url.endsWith('/tasks/task-1/feedback/fb-1') && init?.method === 'DELETE') {
        return new Response(JSON.stringify({ id: 'fb-1', taskId: 'task-1', status: 'withdrawn' }), {
          status: 200,
          headers: { 'Content-Type': 'application/json' },
        });
      }
      if (url.endsWith('/feedback-client.js')) {
        return new Response('window.AhFeedback={protocol:"ah.feedback.v1"};', {
          status: 200,
          headers: {
            'Content-Type': 'application/javascript',
            'X-AH-Feedback-Client-Version': '1.0.0',
          },
        });
      }

      throw new Error(`unexpected REST client request: ${url}`);
    });
    const client = new ApiClient({
      baseUrl: 'http://localhost:8080/api/v1',
      fetch: fetchMock as typeof fetch,
    });

    await expect(
      client.createFeedback('task-1', {
        type: 'custom_form',
        question: 'Deploy?',
        sessionId: 'session-1',
        attachments: [{ type: 'image', src: 'assets/preview.png' }],
        context: { release: 'm17' },
        timeout: '30m',
      }),
    ).resolves.toEqual(created);
    await expect(
      client.listFeedback('task-1', {
        status: 'pending',
        type: 'custom_form',
        sessionId: 'session-1',
      }),
    ).resolves.toEqual({ taskId: 'task-1', items: [item], total: 1 });
    await expect(client.getFeedback('task-1', 'fb-1')).resolves.toEqual(item);
    await expect(
      client.respondToFeedback('task-1', 'fb-1', {
        response: { deploy: true },
        comment: 'approved',
      }),
    ).resolves.toEqual(respondResponse);
    await expect(client.listFeedbackContent('task-1', 'fb-1')).resolves.toEqual(contentList);
    await expect(
      client.putFeedbackContent(
        'task-1',
        'fb-1',
        'assets/preview.png',
        new Uint8Array([1, 2, 3]),
        'image/png',
      ),
    ).resolves.toEqual(putResponse);
    const raw = await client.getFeedbackContent('task-1', 'fb-1', 'assets/preview.png');
    expect(raw.headers.get('content-type')).toBe('image/png');
    await expect(
      client.deleteFeedbackContent('task-1', 'fb-1', 'assets/preview.png'),
    ).resolves.toBeUndefined();
    await expect(client.deleteFeedback('task-1', 'fb-1')).resolves.toMatchObject({
      id: 'fb-1',
      status: 'withdrawn',
    });
    await expect(client.getFeedbackClientScript()).resolves.toContain('ah.feedback.v1');

    expect(fetchMock).toHaveBeenCalledTimes(10);
  });
});
