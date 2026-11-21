/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The feedback kit (specs/Agent-Feedback.md § The feedback kit) at the REST
 * server's paths: `/api/v1/feedback-kit.css`, `/api/v1/feedback-client.js`
 * and `/api/v1/feedback-kit.md`, read from the one copy in
 * assets/feedback-kit/ that the REST server embeds (no copies here).
 * `AH_FEEDBACK_KIT_DIR` overrides where that directory is.
 */

import * as fs from 'node:fs';
import type * as http from 'node:http';
import * as path from 'node:path';
import { fileURLToPath } from 'node:url';

/** assets/feedback-kit/, from this file (webui/mock-server/{src,dist}/). */
export const FEEDBACK_KIT_DIR =
  process.env['AH_FEEDBACK_KIT_DIR'] ||
  path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../../../assets/feedback-kit');

/** Each served file and its content type, as the REST server sends them. */
export const FEEDBACK_KIT_FILES: Record<string, { file: string; contentType: string }> = {
  '/api/v1/feedback-client.js': {
    file: 'feedback-client.js',
    contentType: 'application/javascript; charset=utf-8',
  },
  '/api/v1/feedback-kit.css': { file: 'feedback-kit.css', contentType: 'text/css; charset=utf-8' },
  '/api/v1/feedback-kit.md': {
    file: 'feedback-kit.md',
    contentType: 'text/markdown; charset=utf-8',
  },
};

/** Serves one of the kit's files; false when `pathname` is not one. */
export function handleFeedbackKitRoute(
  req: http.IncomingMessage,
  res: http.ServerResponse,
  pathname: string,
): boolean {
  const entry = FEEDBACK_KIT_FILES[pathname];
  if (!entry || (req.method !== 'GET' && req.method !== 'HEAD')) return false;
  let body: Buffer;
  try {
    body = fs.readFileSync(path.join(FEEDBACK_KIT_DIR, entry.file));
  } catch {
    res.writeHead(404, { 'Content-Type': 'text/plain; charset=utf-8' });
    res.end(`feedback kit file missing: ${entry.file}`);
    return true;
  }
  res.writeHead(200, {
    'Content-Type': entry.contentType,
    'X-Content-Type-Options': 'nosniff',
    'X-Ah-Feedback-Protocol': 'ah.feedback.v1',
  });
  res.end(req.method === 'HEAD' ? undefined : body);
  return true;
}
