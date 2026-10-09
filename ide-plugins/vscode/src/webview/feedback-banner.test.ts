/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The sidebar's feedback banner, rendered by the extension's own runner
 * (Design-First M4, editor surface).
 *
 * The banner component the webview mounts is rendered to HTML (the vitest
 * config compiles Solid for the server, so no editor or browser is needed)
 * from the shared `ReplyInputVM` the webview drives it with, which the
 * extension resolves through the built `@agent-harbor/webui-shared` package
 * exactly as its bundle does. Nothing is mocked.
 */

import { renderToString } from 'solid-js/web';
import { describe, expect, it } from 'vitest';

import type { FeedbackResponseItem } from '@agent-harbor/webui-shared/api';
import { DERIVED_MOCKUP_DISCLAIMER } from '@agent-harbor/webui-shared/viewmodel/mockup-disclaimer-vm';
import { createReplyInputSnapshot } from '@agent-harbor/webui-shared/viewmodel/reply-input-vm';

import { withTestLog } from '../__tests__/test-log.js';
import { FeedbackBanner } from './feedback-banner.js';

const QUESTION = 'Is this the change you want on the settings screen?';
const MOCKUP_HALF = 'This is a visual mockup, not a rendering of your actual product.';
const DIFFERENCES_HALF =
  'Differences from your real screens are artifacts of the mockup, not proposed changes.';

/** A pending request whose one attachment is `attachment`. */
function pending(attachment: Record<string, unknown>): FeedbackResponseItem {
  return {
    id: '41',
    taskId: 'task-1',
    type: 'question',
    question: QUESTION,
    status: 'pending',
    createdAt: '2026-10-09T10:00:00.000Z',
    updatedAt: '2026-10-09T10:00:00.000Z',
    links: {
      self: '/api/v1/tasks/task-1/feedback/41',
      respond: '/api/v1/tasks/task-1/feedback/41/respond',
    },
    attachments: [attachment],
  } as unknown as FeedbackResponseItem;
}

/** Render the banner the webview shows for `request`. */
function renderBanner(request: FeedbackResponseItem) {
  const snapshot = createReplyInputSnapshot({
    task: { taskId: 'task-1' },
    pendingFeedback: [request],
    draft: '',
    mode: 'single-line',
  });
  const banner = snapshot.banner;
  if (!banner) throw new Error('no banner for a pending request');
  const html = renderToString(() => FeedbackBanner({ banner }));
  const text = html
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#39;/g, "'")
    .replace(/\s+/g, ' ');
  return { snapshot, html, text };
}

const MOCKUP = {
  id: 'mockup-settings',
  type: 'image',
  src: 'assets/mockup-settings.png',
  sourceCapture: { screen: 'fixture-settings', src: 'assets/captures/fixture-settings.png' },
  derived: { disclaimer: DERIVED_MOCKUP_DISCLAIMER },
};

describe('VS Code feedback banner', () => {
  /**
   * The editor shows a derived mockup's disclaimer with the request, and
   * refuses a request whose mockup lost it.
   *
   * @tag agent-question
   * @spec specs/Design-First-Product-Development.md
   * @spec specs/Agent-Feedback.md
   */
  it('unit_vscode_feedback_banner_shows_the_derived_mockup_disclaimer', () =>
    withTestLog('unit_vscode_feedback_banner_shows_the_derived_mockup_disclaimer', async log => {
      // A derived mockup: the question and both halves, in a note.
      const derived = renderBanner(pending(MOCKUP));
      await log.append(`derived=${derived.html}`);
      expect(derived.snapshot.state).toBe('ready');
      expect(derived.text).toContain(QUESTION);
      expect(derived.text).toContain(MOCKUP_HALF);
      expect(derived.text).toContain(DIFFERENCES_HALF);
      expect(derived.html).toMatch(/role="note"[^>]*data-testid="mockup-disclaimer"/);

      // The forgetful agent: the capture link alone still brings the disclaimer.
      const { derived: _marker, ...unmarked } = MOCKUP;
      const implied = renderBanner(pending(unmarked));
      expect(implied.text).toContain(MOCKUP_HALF);
      expect(implied.text).toContain(DIFFERENCES_HALF);

      // An ordinary attachment: no disclaimer.
      const plain = renderBanner(pending({ type: 'image', src: 'assets/chart.png' }));
      expect(plain.text).toContain(QUESTION);
      expect(plain.html).not.toContain('mockup-disclaimer');

      // The disclaimer suppressed: the request is refused, not shown bare,
      // and the reply box is disabled.
      const suppressed = renderBanner(pending({ ...MOCKUP, derived: {} }));
      await log.append(`suppressed=${suppressed.html}`);
      expect(suppressed.snapshot.state).toBe('disabled');
      expect(suppressed.html).toMatch(/role="alert"[^>]*data-testid="feedback-refusal"/);
      expect(suppressed.html).not.toContain('data-testid="feedback-question"');
      expect(suppressed.text).toMatch(/without its disclaimer/);
    }));
});
