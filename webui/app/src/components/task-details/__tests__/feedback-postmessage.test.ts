// Copyright 2026 Schelling Point Labs Inc
// SPDX-License-Identifier: AGPL-3.0-only

import { resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it, vi } from 'vitest';
import * as webuiRenderer from '../feedback-postmessage';
import { createFeedbackMessageHandler, FEEDBACK_PROTOCOL } from '../feedback-postmessage';
// The entry point the editor extensions build against
// (ide-plugins/vscode depends on @agent-harbor/webui-shared).
import * as editorRenderer from '@agent-harbor/webui-shared/lib/feedback-postmessage';

describe('custom feedback iframe postMessage validation', () => {
  it('test_feedback_iframe_postmessage_security', () => {
    const onSubmit = vi.fn();
    const onReady = vi.fn();
    const onResize = vi.fn();
    const expectedOrigin = 'https://api.example.test';
    const feedbackId = 'fb-123';

    const handler = createFeedbackMessageHandler({
      expectedOrigin,
      feedbackId,
      onSubmit,
      onReady,
      onResize,
    });

    const validSubmit = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.submit',
        feedbackId,
        payload: { response: { name: 'Zoe', priority: 2 } },
      },
    });
    handler(validSubmit);
    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ name: 'Zoe', priority: 2 });

    const validReady = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.ready',
        feedbackId,
      },
    });
    handler(validReady);
    expect(onReady).toHaveBeenCalledTimes(1);

    const validResize = new MessageEvent('message', {
      origin: expectedOrigin,
      data: {
        protocol: FEEDBACK_PROTOCOL,
        version: '1.0.0',
        type: 'ah.feedback.resize',
        feedbackId,
        payload: { height: 480 },
      },
    });
    handler(validResize);
    expect(onResize).toHaveBeenCalledWith({ height: 480, width: undefined });

    const droppedMessages = [
      new MessageEvent('message', {
        origin: 'https://evil.example.test',
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { pwned: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: 'not-an-envelope',
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId: 'wrong-feedback',
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: 'ah.feedback.v2',
          version: '2.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.navigate',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { notResponse: true },
        },
      }),
    ];

    for (const message of droppedMessages) {
      handler(message);
    }

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onReady).toHaveBeenCalledTimes(1);
    expect(onResize).toHaveBeenCalledTimes(1);
  });

  it('accepts opaque-origin sandbox messages only from the hosted iframe window', () => {
    const onSubmit = vi.fn();
    const feedbackId = 'fb-sandboxed';
    const handler = createFeedbackMessageHandler({
      expectedOrigin: 'null',
      feedbackId,
      iframeWindow: window,
      onSubmit,
    });

    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: window,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { deploy: true } },
        },
      }),
    );

    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: null,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { ignored: true } },
        },
      }),
    );

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ deploy: true });
  });

  it('resolves the current iframe window after hydration replaces it', () => {
    const onSubmit = vi.fn();
    const feedbackId = 'fb-hydrated';
    const serverRenderedWindow = {} as Window;
    const hydratedWindow = {} as Window;
    let currentWindow = serverRenderedWindow;
    const handler = createFeedbackMessageHandler({
      expectedOrigin: 'null',
      feedbackId,
      iframeWindow: () => currentWindow,
      onSubmit,
    });

    currentWindow = hydratedWindow;
    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: serverRenderedWindow,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { stale: true } },
        },
      }),
    );
    handler(
      new MessageEvent('message', {
        origin: 'null',
        source: hydratedWindow,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload: { response: { deploy: true } },
        },
      }),
    );

    expect(onSubmit).toHaveBeenCalledTimes(1);
    expect(onSubmit).toHaveBeenCalledWith({ deploy: true });
  });
});

describe('annotated feedback across renderers', () => {
  /**
   * Both consumers of the postMessage contract handle annotated responses
   * identically.
   *
   * The WebUI hosts feedback iframes through `../feedback-postmessage`; the
   * editor extensions reach the contract through the
   * `@agent-harbor/webui-shared/lib/feedback-postmessage` entry. The spec
   * requires one renderer shared at parity, so the two must be the SAME
   * implementation (identity, not a copy), and the same stream of annotated
   * envelopes must produce the same submissions through each: annotations
   * merged into `response.annotations` after any the page put there, and
   * malformed annotations dropping the whole message rather than being
   * stripped. Fails if annotation forks the single shared renderer the spec
   * requires.
   *
   * Inside this suite both import specifiers resolve to webui-shared's
   * sources (see the aliases in vitest.config.ts), but the editor extension
   * does not: its bundler resolves the package `exports` map to the BUILT
   * module in `webui/shared/dist/client`. So the same envelope stream is also
   * driven through that built artifact, which is exactly the code the editor
   * ships; a stale or diverging build fails here rather than in the editor.
   * (`just webui-test-unit` builds the libraries before running this suite.)
   *
   * @tag agent-question
   * @spec specs/Agent-Feedback.md
   */
  it('test_the_webui_and_editor_renderers_stay_at_parity', async () => {
    // No fork: the WebUI exposes exactly the shared contract, and every
    // export is the shared implementation itself rather than a copy.
    expect(Object.keys(webuiRenderer).sort()).toEqual(Object.keys(editorRenderer).sort());
    expect(webuiRenderer.createFeedbackMessageHandler).toBe(
      editorRenderer.createFeedbackMessageHandler,
    );
    expect(webuiRenderer.isValidFeedbackIframeMessage).toBe(
      editorRenderer.isValidFeedbackIframeMessage,
    );
    expect(webuiRenderer.submittedResponse).toBe(editorRenderer.submittedResponse);
    expect(webuiRenderer.FEEDBACK_PROTOCOL).toBe(editorRenderer.FEEDBACK_PROTOCOL);
    expect(webuiRenderer.FEEDBACK_PARENT_INIT_TYPE).toBe(editorRenderer.FEEDBACK_PARENT_INIT_TYPE);

    const feedbackId = 'fb-annotated';
    const expectedOrigin = 'null';
    const pin = (attachmentId: string, comment?: string) => ({
      attachmentId,
      mark: { kind: 'pin', at: { x: 0.25, y: 0.75 } },
      ...(comment !== undefined ? { comment } : {}),
    });
    const stroke = {
      attachmentId: 'mockup',
      mark: {
        kind: 'freehand',
        points: [
          { x: 0.1, y: 0.1 },
          { x: 0.2, y: 0.3 },
        ],
      },
    };
    const submit = (payload: unknown) =>
      new MessageEvent('message', {
        origin: expectedOrigin,
        data: {
          protocol: FEEDBACK_PROTOCOL,
          version: '1.0.0',
          type: 'ah.feedback.submit',
          feedbackId,
          payload,
        },
      });
    const envelopes = [
      // Annotations beside the response are merged into it.
      submit({ response: { verdict: 'close' }, annotations: [pin('mockup', 'Too small')] }),
      // Annotations the page put in the response come first, then the
      // envelope's.
      submit({ response: { verdict: 'redo', annotations: [stroke] }, annotations: [pin('hero')] }),
      // An unannotated response is untouched.
      submit({ response: { verdict: 'ship' } }),
      // Malformed annotations drop the message: a picture is not a mark...
      submit({
        response: { verdict: 'lost' },
        annotations: [{ attachmentId: 'mockup', mark: { kind: 'bitmap', png: 'AAAA' } }],
      }),
      // ...a location outside the attachment is not a location on it...
      submit({
        response: { verdict: 'lost' },
        annotations: [{ attachmentId: 'mockup', mark: { kind: 'pin', at: { x: 2, y: 0 } } }],
      }),
      // ...and marks cannot ride on a non-object response.
      submit({ response: 'plain text', annotations: [pin('mockup')] }),
      submit({ response: { verdict: 'lost', annotations: 'data:image/png;base64,AAAA' } }),
    ];

    const run = (factory: typeof editorRenderer.createFeedbackMessageHandler) => {
      const onSubmit = vi.fn();
      const handler = factory({ expectedOrigin, feedbackId, onSubmit });
      envelopes.forEach(envelope => handler(envelope));
      return onSubmit.mock.calls.map(call => call[0]);
    };
    const fromWebui = run(webuiRenderer.createFeedbackMessageHandler);
    const fromEditor = run(editorRenderer.createFeedbackMessageHandler);
    // The build the editor bundles (the package's browser `exports` target).
    // `__dirname` is provided by vitest's module runner; the URL must be a
    // file: URL so Node loads the built ESM natively, as a bundler would.
    const editorBuildUrl = pathToFileURL(
      resolve(__dirname, '../../../../../shared/dist/client/lib/feedback-postmessage.js'),
    );
    const editorBuild = (await import(
      /* @vite-ignore */ editorBuildUrl.href
    )) as typeof editorRenderer;
    expect(Object.keys(editorBuild).sort()).toEqual(Object.keys(editorRenderer).sort());
    const fromEditorBuild = run(editorBuild.createFeedbackMessageHandler);

    const expected = [
      { verdict: 'close', annotations: [pin('mockup', 'Too small')] },
      { verdict: 'redo', annotations: [stroke, pin('hero')] },
      { verdict: 'ship' },
    ];
    expect(fromWebui).toEqual(expected);
    expect(fromEditor).toEqual(expected);
    expect(fromEditor).toEqual(fromWebui);
    expect(fromEditorBuild).toEqual(expected);
  });
});
