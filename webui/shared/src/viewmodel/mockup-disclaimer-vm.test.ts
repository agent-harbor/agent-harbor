/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The derived-mockup disclaimer at render time (Design-First M4).
 *
 * Nothing here is mocked. The surfaces are driven through their real
 * rendering code: the WebUI's feedback component and the editor's reply
 * banner are Solid components rendered to HTML (this package's test config
 * compiles Solid for the server, so they render without a browser), and the
 * tray's menu and notification are the tray's own pure functions, fed the
 * feed the REST server served for a derived mockup
 * (tests/fixtures/feedback-channels/tray-derived-feed.json, recorded and
 * checked by crates/ah-rest-server/tests/feedback_channel_symmetry.rs).
 */

import { appendFile, mkdir, readFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { renderToString } from 'solid-js/web';
import { describe, expect, it } from 'vitest';

import type { FeedbackResponseItem } from '../api.js';
import {
  DERIVED_MOCKUP_DISCLAIMER,
  MOCKUP_DISCLAIMER,
  MockupDisclaimerError,
  assertMockupDisclaimerShown,
  presentFeedbackAttachment,
  requestMockupDisclaimer,
} from './mockup-disclaimer-vm.js';
import { createReplyInputSnapshot } from './reply-input-vm.js';
// The three surfaces' own rendering code.
import { FeedbackResponse } from '../../../app/src/components/task-details/FeedbackResponse.js';
import { FeedbackBanner } from '../../../../ide-plugins/vscode/src/webview/feedback-banner.js';
import {
  feedbackMenuSection,
  feedbackNotification,
  parseTrayFeedbackFeed,
  trayFeedbackEntries,
} from '../../../../electron-app/src/main/tray-activity.js';

const repoFile = (path: string) => fileURLToPath(new URL(`../../../../${path}`, import.meta.url));

/** One log file per test, named in the failure when the test fails. */
async function withLog(name: string, run: (log: (line: string) => Promise<void>) => Promise<void>) {
  const dir = join(tmpdir(), 'ah-webui-shared-tests');
  await mkdir(dir, { recursive: true });
  const path = join(dir, `${name}-${process.pid}-${Date.now()}.log`);
  const log = (line: string) => appendFile(path, `${line}\n`);
  await log(`START ${name}`);
  try {
    await run(log);
  } catch (error) {
    await log(`FAIL ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`);
    throw new Error(`${name} failed; log: ${path}`, { cause: error });
  }
}

/**
 * The derived mockup, as the REST server serves it: a mockup of the settings
 * screen built from its capture, carrying the marker the capture link implies.
 * The same attachment the server test records the tray feed for.
 */
const DERIVED_ATTACHMENT = {
  id: 'mockup-settings',
  type: 'image' as const,
  src: 'assets/mockup-settings.png',
  width: 968,
  height: 644,
  sourceCapture: { screen: 'fixture-settings', src: 'assets/captures/fixture-settings.png' },
  derived: { disclaimer: DERIVED_MOCKUP_DISCLAIMER },
};

const QUESTION = 'Is this the change you want on the settings screen?';

function feedbackItem(attachments: unknown[]): FeedbackResponseItem {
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
    attachments: attachments as FeedbackResponseItem['attachments'],
  } as FeedbackResponseItem;
}

/** Visible text of server-rendered HTML: tags dropped, entities decoded. */
function visibleText(html: string): string {
  return html
    .replace(/<!--[\s\S]*?-->/g, '')
    .replace(/<[^>]+>/g, ' ')
    .replace(/&#39;/g, "'")
    .replace(/&quot;/g, '"')
    .replace(/&lt;/g, '<')
    .replace(/&gt;/g, '>')
    .replace(/&amp;/g, '&')
    .replace(/\s+/g, ' ');
}

/** The WebUI's feedback component, rendered for `attachment`. */
function renderWebui(attachment: unknown): string {
  return renderToString(() =>
    FeedbackResponse({
      feedbackId: '41',
      taskId: 'task-1',
      feedbackType: 'question',
      question: QUESTION,
      attachments: [attachment as typeof DERIVED_ATTACHMENT],
      contentUrl: '/api/v1/tasks/task-1/feedback/41/content/',
      onRespond: () => {},
    }),
  );
}

/** The editor's reply banner, rendered for a request carrying `attachment`. */
function renderEditor(attachment: unknown): { html: string; refusal: string | undefined } {
  const snapshot = createReplyInputSnapshot({
    task: { taskId: 'task-1' },
    pendingFeedback: [feedbackItem([attachment])],
    draft: '',
    mode: 'single-line',
  });
  const banner = snapshot.banner;
  if (!banner) throw new Error('the editor shows no banner for a pending request');
  return { html: renderToString(() => FeedbackBanner({ banner })), refusal: banner.refusal };
}

describe('derived mockup disclaimer', () => {
  /**
   * Attempting to present a derived mockup with the disclaimer suppressed
   * fails.
   *
   * The derived mockup is presented with its disclaimer, both halves. Then
   * every way of suppressing it is tried on the same attachment: dropping
   * the text from the marker, reducing the marker to `true`, rewording the
   * text so it loses a half, adding a field beside it, and moving it out of
   * the marker -- each is refused by the shared presenter that every surface
   * renders through, and refuses the whole request it sits in, even beside a
   * well-formed attachment or under an option. Dropping the marker from a
   * mockup that still names its source capture does not suppress anything:
   * the capture link implies it. The presentation is frozen, so a surface
   * cannot delete the disclaimer from it, and the render-time gate refuses
   * text that omits either half. Fails if the disclaimer is advisory, since
   * the whole point is that a well-meaning agent forgetting it corrupts the
   * feedback.
   *
   * @tag agent-question
   * @spec specs/Design-First-Product-Development.md
   * @spec specs/Agent-Feedback.md
   */
  it('test_a_derived_attachment_cannot_render_without_its_disclaimer', () =>
    withLog('test_a_derived_attachment_cannot_render_without_its_disclaimer', async log => {
      // The disclaimer states both halves, and is exactly the contract's text.
      expect(MOCKUP_DISCLAIMER.text).toBe(DERIVED_MOCKUP_DISCLAIMER);
      expect(MOCKUP_DISCLAIMER.mockup).toMatch(
        /visual mockup, not a rendering of your actual product/,
      );
      expect(MOCKUP_DISCLAIMER.differences).toMatch(
        /artifacts of the mockup, not proposed changes/,
      );
      // ...and the TypeScript text is the one the published contract allows.
      const openapi = JSON.parse(
        await readFile(repoFile('public-repo/api/openapi.json'), 'utf8'),
      ) as {
        components: { schemas: { MockupDisclaimer: { enum: string[] } } };
      };
      expect(openapi.components.schemas.MockupDisclaimer.enum).toEqual([DERIVED_MOCKUP_DISCLAIMER]);

      const presented = presentFeedbackAttachment(DERIVED_ATTACHMENT);
      expect(presented.disclaimer).toBe(MOCKUP_DISCLAIMER);
      expect(presentFeedbackAttachment({ type: 'image', src: 'a.png' }).disclaimer).toBeUndefined();

      const { derived: _marker, ...unmarked } = DERIVED_ATTACHMENT;
      const reworded = 'This is a visual mockup, not a rendering of your actual product.';
      const suppressed: Array<[string, unknown]> = [
        ['disclaimer dropped from the marker', { ...DERIVED_ATTACHMENT, derived: {} }],
        ['marker reduced to a boolean', { ...DERIVED_ATTACHMENT, derived: true }],
        ['disclaimer emptied', { ...DERIVED_ATTACHMENT, derived: { disclaimer: '' } }],
        [
          'disclaimer reworded to one half',
          { ...DERIVED_ATTACHMENT, derived: { disclaimer: reworded } },
        ],
        [
          'a field beside the disclaimer',
          {
            ...DERIVED_ATTACHMENT,
            derived: { disclaimer: DERIVED_MOCKUP_DISCLAIMER, hidden: true },
          },
        ],
        [
          'disclaimer moved out of the marker',
          { ...unmarked, sourceCapture: undefined, disclaimer: DERIVED_MOCKUP_DISCLAIMER },
        ],
      ];
      for (const [label, attachment] of suppressed) {
        await log(`${label}: ${JSON.stringify(attachment)}`);
        expect(() => presentFeedbackAttachment(attachment), label).toThrow(MockupDisclaimerError);
        // One bad mockup refuses the request, wherever it sits.
        expect(
          () =>
            requestMockupDisclaimer({
              attachments: [{ type: 'image', src: 'ok.png' }, attachment],
            }),
          label,
        ).toThrow(MockupDisclaimerError);
        expect(
          () =>
            requestMockupDisclaimer({
              options: [{ id: 'a', label: 'A', attachments: [attachment] }],
            }),
          label,
        ).toThrow(MockupDisclaimerError);
      }

      // Forgetting the marker on a capture-derived mockup suppresses nothing.
      expect(presentFeedbackAttachment(unmarked).disclaimer).toBe(MOCKUP_DISCLAIMER);
      expect(requestMockupDisclaimer({ attachments: [unmarked] })).toBe(MOCKUP_DISCLAIMER);

      // The presentation cannot be stripped of its disclaimer on the way out.
      expect(() => {
        delete (presented as { disclaimer?: unknown }).disclaimer;
      }).toThrow(TypeError);
      expect(() => Object.assign(presented, { disclaimer: undefined })).toThrow(TypeError);
      expect(presented.disclaimer).toBe(MOCKUP_DISCLAIMER);

      // The render-time gate refuses rendered text that omits a half.
      const gate = (rendered: string) => () =>
        assertMockupDisclaimerShown(MOCKUP_DISCLAIMER, rendered, 'a test surface');
      expect(gate(QUESTION)).toThrow(MockupDisclaimerError);
      expect(gate(`${QUESTION} ${MOCKUP_DISCLAIMER.mockup}`)).toThrow(/without its disclaimer/);
      expect(gate(`${QUESTION} ${MOCKUP_DISCLAIMER.differences}`)).toThrow(MockupDisclaimerError);
      expect(
        gate(`${QUESTION}\n${MOCKUP_DISCLAIMER.mockup}\n${MOCKUP_DISCLAIMER.differences}`),
      ).not.toThrow();
      expect(() =>
        assertMockupDisclaimerShown(undefined, QUESTION, 'a test surface'),
      ).not.toThrow();
    }));

  /**
   * WebUI, tray popup and editor rendering all display it for the same
   * attachment.
   *
   * One derived mockup, as the REST server serves it, goes through each
   * surface's own rendering code: the WebUI's feedback component (the
   * disclaimer is in the same figure as the mockup and precedes it, marked as
   * a note), the editor's reply banner (with the question), and the tray --
   * its menu rows and its notification, built from the feed the server
   * actually served for that request. Each rendered text carries both halves.
   * With the disclaimer suppressed, the WebUI shows a refusal instead of the
   * mockup, the editor a refusal instead of the question, and the tray refuses
   * the feed. Fails if the lightweight surface omits it, which is where a
   * user is most likely to glance and misread.
   *
   * @tag agent-question
   * @spec specs/Design-First-Product-Development.md
   * @spec specs/Agent-Feedback.md
   */
  it('test_every_surface_shows_the_disclaimer', () =>
    withLog('test_every_surface_shows_the_disclaimer', async log => {
      // --- WebUI ---
      const webui = renderWebui(DERIVED_ATTACHMENT);
      await log(`webui=${webui}`);
      assertMockupDisclaimerShown(MOCKUP_DISCLAIMER, visibleText(webui), 'the WebUI');
      const figure = webui.slice(webui.indexOf('<figure'), webui.indexOf('</figure>'));
      const note = figure.indexOf('data-testid="mockup-disclaimer"');
      expect(note, 'the disclaimer sits in the mockup figure').toBeGreaterThan(-1);
      expect(figure.slice(0, figure.indexOf('>', note))).toContain('role="note"');
      expect(note, 'the disclaimer precedes the mockup').toBeLessThan(
        figure.indexOf('data-attachment-id="mockup-settings" data-attachment-type'),
      );

      // --- Editor ---
      const editor = renderEditor(DERIVED_ATTACHMENT);
      await log(`editor=${editor.html}`);
      expect(editor.refusal).toBeUndefined();
      const editorText = visibleText(editor.html);
      expect(editorText).toContain(QUESTION);
      assertMockupDisclaimerShown(MOCKUP_DISCLAIMER, editorText, 'the editor');
      expect(editor.html).toContain('role="note"');

      // --- Tray ---
      const feed = JSON.parse(
        await readFile(repoFile('tests/fixtures/feedback-channels/tray-derived-feed.json'), 'utf8'),
      ) as { items: Array<Record<string, unknown>> };
      await log(`tray feed=${JSON.stringify(feed)}`);
      const [entry] = trayFeedbackEntries(parseTrayFeedbackFeed(feed));
      if (!entry) throw new Error('the tray feed lists no request');
      expect(entry.question).toBe(QUESTION);
      const menu = feedbackMenuSection([entry])
        .map(row => row.label)
        .join('\n');
      const notification = feedbackNotification(entry, 'Open it from the tray.');
      await log(`tray menu=${menu}\nnotification=${JSON.stringify(notification)}`);
      assertMockupDisclaimerShown(MOCKUP_DISCLAIMER, menu, 'the tray menu');
      assertMockupDisclaimerShown(MOCKUP_DISCLAIMER, notification.body, 'the tray notification');

      // --- The same attachment with its disclaimer suppressed ---
      const suppressed = { ...DERIVED_ATTACHMENT, derived: {} };
      const refusedWebui = renderWebui(suppressed);
      await log(`refused webui=${refusedWebui}`);
      expect(refusedWebui).toContain('data-testid="mockup-disclaimer-refusal"');
      expect(refusedWebui, 'no mockup is shown without its disclaimer').not.toContain('<img');
      const refusedEditor = renderEditor(suppressed);
      expect(refusedEditor.refusal).toMatch(/without its disclaimer/);
      expect(refusedEditor.html).toContain('data-testid="feedback-refusal"');
      expect(refusedEditor.html).not.toContain('data-testid="feedback-question"');
      const strippedFeed = JSON.parse(JSON.stringify(feed)) as typeof feed;
      strippedFeed.items[0]!['derived'] = {};
      expect(() => parseTrayFeedbackFeed(strippedFeed)).toThrow(/without its disclaimer/);
    }));
});
