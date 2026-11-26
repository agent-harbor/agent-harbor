/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Real file attachments for chat adapters (`ah ask --upload`; Proposed in
 * specs/CLI/ai-workflow.md § "Planned Changes: Real File Attachments and
 * Truthful Timeouts for `ah ask`").
 *
 * The adapters share three steps here:
 *
 * 1. `loadAttachments` reads each file once. The bytes it returns are what is
 *    sent, and what `AttachedFileInfo` (name, size, SHA-256) describes, so the
 *    run's record of what the reviewer was given cannot drift from the upload,
 *    even if the file changes on disk meanwhile.
 * 2. `countAttachmentNames` / `waitForAttachmentNames` decide whether the page
 *    shows each file as an attachment. A name counts when an element's own text
 *    is exactly the name, or its `title` is, or its `aria-label` contains it.
 *    The counts are compared with a baseline taken before attaching, so an
 *    attachment of the same name already on the page (a continued
 *    conversation) does not confirm a new one.
 * 3. `attachmentsNotShown` builds the loud failure that ends a submit when an
 *    attachment does not show: nothing is sent.
 */

import { createHash } from 'node:crypto';
import { promises as fs } from 'node:fs';
import type { Frame } from 'playwright';
import { ChatError } from './errors.js';
import type { AttachedFileInfo, AttachmentSpec, DeliveryRecord, TextDigest } from './types.js';

/** A file read for attaching: the bytes to send and their description. */
export interface LoadedAttachment {
  name: string;
  mimeType: string;
  data: Buffer;
  info: AttachedFileInfo;
}

/** Default wait for every attachment to show (2 minutes). */
export const DEFAULT_ATTACH_CONFIRM_TIMEOUT_MS = 120000;

/**
 * MIME types for the file kinds a review bundle is made of. Anything else is
 * sent as `application/octet-stream`, which both services accept for upload
 * and classify themselves. https://www.iana.org/assignments/media-types/
 */
const MIME_TYPES: Record<string, string> = {
  md: 'text/markdown',
  markdown: 'text/markdown',
  txt: 'text/plain',
  org: 'text/plain',
  json: 'application/json',
  xml: 'application/xml',
  html: 'text/html',
  pdf: 'application/pdf',
  zip: 'application/zip',
};

/** The MIME type an attachment is sent with, by its file name's extension. */
export function mimeTypeFor(name: string): string {
  const dot = name.lastIndexOf('.');
  const extension = dot >= 0 ? name.slice(dot + 1).toLowerCase() : '';
  return MIME_TYPES[extension] ?? 'application/octet-stream';
}

/**
 * Read every attachment. Refuses a path that is not a non-empty regular file,
 * and two attachments with one name (the page could not show them apart).
 */
export async function loadAttachments(specs: AttachmentSpec[]): Promise<LoadedAttachment[]> {
  const seen = new Set<string>();
  const loaded: LoadedAttachment[] = [];
  for (const spec of specs) {
    if (seen.has(spec.name)) {
      throw new ChatError('ServiceError', `two attachments are named ${JSON.stringify(spec.name)}`);
    }
    seen.add(spec.name);
    const stat = await fs.stat(spec.path).catch((error: unknown) => {
      throw new ChatError('ServiceError', `cannot read attachment ${spec.path}: ${String(error)}`);
    });
    if (!stat.isFile()) {
      throw new ChatError('ServiceError', `attachment ${spec.path} is not a regular file`);
    }
    const data = await fs.readFile(spec.path);
    if (data.length === 0) {
      throw new ChatError('ServiceError', `attachment ${spec.path} is empty`);
    }
    const info: AttachedFileInfo = {
      name: spec.name,
      bytes: data.length,
      sha256: createHash('sha256').update(data).digest('hex'),
    };
    // The caller inspected the file before submitting; a file that changed
    // since is refused here, before anything is attached or sent, so what is
    // sent is what the caller recorded.
    if (
      (spec.bytes !== undefined && spec.bytes !== info.bytes) ||
      (spec.sha256 !== undefined && spec.sha256 !== info.sha256)
    ) {
      throw new ChatError(
        'ServiceError',
        `attachment ${spec.path} changed since it was inspected ` +
          `(${spec.bytes ?? '?'} bytes, sha256 ${spec.sha256 ?? '?'}; now ${info.bytes} bytes, ` +
          `sha256 ${info.sha256}); nothing was attached or sent`,
      );
    }
    loaded.push({ name: spec.name, mimeType: mimeTypeFor(spec.name), data, info });
  }
  return loaded;
}

/** How many elements of the page show each name as an attachment. */
export async function countAttachmentNames(frame: Frame, names: string[]): Promise<number[]> {
  return frame
    .evaluate(wanted => {
      const shown = (element: Element, name: string): boolean => {
        if (element.closest('[contenteditable="true"], textarea')) return false;
        const own =
          element.children.length === 0 &&
          (element.textContent ?? '').replace(/\s+/g, ' ').trim() === name;
        return (
          own ||
          element.getAttribute('title') === name ||
          (element.getAttribute('aria-label') ?? '').includes(name)
        );
      };
      const all = Array.from(document.querySelectorAll('body *'));
      return wanted.map(name => all.filter(element => shown(element, name)).length);
    }, names)
    .catch(() => names.map(() => 0));
}

/**
 * Wait until every name shows more often than in `baseline`, or the deadline
 * passes. Returns the names that never showed (empty when all did).
 */
export async function waitForAttachmentNames(
  frame: Frame,
  names: string[],
  baseline: number[],
  timeoutMs: number,
): Promise<string[]> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const counts = await countAttachmentNames(frame, names);
    const missing = names.filter((_, i) => counts[i] <= baseline[i]);
    if (missing.length === 0 || Date.now() >= deadline) return missing;
    await new Promise(resolve => setTimeout(resolve, 250));
  }
}

/** The failure of a submit whose attachments did not all show. */
export function attachmentsNotShown(
  service: string,
  missing: string[],
  timeoutMs: number,
): ChatError {
  return new ChatError(
    'ServiceError',
    `${service} did not show ${missing.length === 1 ? 'the attachment' : 'the attachments'} ` +
      `${missing.map(n => JSON.stringify(n)).join(', ')} within ${timeoutMs} ms; nothing was sent`,
    { missing },
  );
}

/** Playwright's `setInputFiles` payloads for `loaded`, in order. */
export function filePayloads(
  loaded: LoadedAttachment[],
): Array<{ name: string; mimeType: string; buffer: Buffer }> {
  return loaded.map(file => ({ name: file.name, mimeType: file.mimeType, buffer: file.data }));
}

/** Length of `text` in Unicode code points (not UTF-16 units). */
export function codePointLength(text: string): number {
  let count = 0;
  for (const _ of text) count++;
  return count;
}

/**
 * Refuse a question too long to be typed next to attachments. The length is
 * in Unicode code points, the unit `ah ask` uses for the same limit
 * (`check_upload_question` in `crates/ah-cli/src/ask_upload.rs`), so a question
 * `ah ask` accepted is never refused here after the browser has started.
 */
export function checkAttachedQuestionLength(prompt: string, maxChars: number): void {
  const chars = codePointLength(prompt);
  if (chars > maxChars) {
    throw new ChatError(
      'ServiceError',
      `with attachments the question is typed as the message and may be at most ` +
        `${maxChars} characters; it is ${chars}`,
    );
  }
}

/** The code-point length and UTF-8 SHA-256 of `text`. */
export function textDigest(text: string): TextDigest {
  return {
    chars: codePointLength(text),
    sha256: createHash('sha256').update(text, 'utf8').digest('hex'),
  };
}

/**
 * Report `record` through `onDelivery`. A failing observer must not change
 * what the submit does, so its error is logged and dropped.
 */
export function reportDelivery(
  onDelivery: ((record: DeliveryRecord) => void) | undefined,
  record: DeliveryRecord,
): void {
  if (!onDelivery) return;
  try {
    onDelivery(record);
  } catch (error) {
    console.warn('[attachments] onDelivery observer failed:', error);
  }
}
