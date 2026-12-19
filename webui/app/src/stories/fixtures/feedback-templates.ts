/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The stand-in feedback requests whose content directory is one of the
 * feedback kit's templates (assets/feedback-kit/templates/, specs/Agent-Feedback.md
 * § The feedback kit). Storybook serves each at the REST route's own path,
 * `/api/v1/tasks/{taskId}/feedback/{feedbackId}/content/` (.storybook/main.ts),
 * so the kit's helper finds the request's id in its URL as it does on the
 * server. No copies: the templates are read where they live.
 */

/** The template behind each stand-in request, by feedback id. */
export const STAND_IN_FEEDBACK_TEMPLATES: Readonly<Record<string, string>> = {
  'fb-memory-plot': 'chart-with-control',
  'fb-layout-variants': 'compare-designs',
  'fb-migration-confirm': 'confirm-diff-diagram',
  'fb-release-demo': 'notice-video',
  'fb-log-retention': 'portable-decision',
};

/** The URL path the kit is served under in Storybook (the files of assets/feedback-kit/). */
export const FEEDBACK_KIT_STATIC_ROOT = '/feedback-kit';

/** The REST route of a request's content directory. */
export function feedbackContentPath(taskId: string, feedbackId: string): string {
  return `/api/v1/tasks/${encodeURIComponent(taskId)}/feedback/${encodeURIComponent(feedbackId)}/content/`;
}

/**
 * Where Storybook's static server has the file a REST path names: the kit's
 * three files (`/api/v1/feedback-kit.css`, `/api/v1/feedback-client.js`,
 * `/api/v1/feedback-kit.md`), and a stand-in request's content (its
 * template's file; a directory is its `index.html`). Null: not the kit's.
 */
export function feedbackKitStaticPath(path: string): string | null {
  const kitFile = /^\/api\/v1\/(feedback-kit\.css|feedback-client\.js|feedback-kit\.md)$/.exec(
    path,
  );
  if (kitFile) return `${FEEDBACK_KIT_STATIC_ROOT}/${kitFile[1]}`;
  const content = /^\/api\/v1\/tasks\/[^/]+\/feedback\/([^/]+)\/content\/(.*)$/.exec(path);
  if (!content) return null;
  const template = STAND_IN_FEEDBACK_TEMPLATES[decodeURIComponent(content[1]!)];
  if (!template) return null;
  const rest = content[2] ?? '';
  return `${FEEDBACK_KIT_STATIC_ROOT}/templates/${template}/${rest === '' || rest.endsWith('/') ? `${rest}index.html` : rest}`;
}
