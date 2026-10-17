/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini conversation turns from the web app's `hNvQHb` read RPC.
 *
 * The RPC (see `adapters/gemini/history-rpc.ts` for the transport) returns
 * the conversation as positional JSON arrays. The positions this module
 * reads were established against live responses; everything is read
 * defensively, so an unexpected shape yields fewer turns, never an exception.
 *
 * A page is `[exchanges, nextPageToken, …]`, exchanges newest first. One
 * exchange (one user prompt and the reply shown for it):
 *
 * ```text
 * [0]  [conversationId, responseId]
 * [2]  user prompt: [[text, ?, ?, ?, uploads], …]
 *        uploads[i][4][j] = [?, ?, fileName, …, mimeType at 11]
 * [3]  reply: [candidates, …, chosenCandidateId at 3, …,
 *              modelLabel at 21, modelId at 31]
 *        candidate = [candidateId, [markdown], [?, citations], …,
 *                     canvases at 30, thinking at 37]
 *        citation  = [[citedText, start, end, …], …, [sources], …]
 *        source    = [url, title, faviconUrl, snippet, …]
 *        canvas    = [fileName, id, title, ?, content, …]
 * [4]  [unixSeconds, nanos]
 * ```
 *
 * The reply Markdown is Gemini's own source text, so headings, lists,
 * tables and fenced code arrive intact. It embeds a few Gemini-specific
 * tokens that the web app replaces at render time; this module does the same:
 *
 * - `http://googleusercontent.com/immersive_entry_chip/N` stands for the
 *   N-th canvas of the candidate, inlined here with its content;
 * - other `http://googleusercontent.com/<kind>/N` placeholders (generated
 *   media) become a visible placeholder line;
 * - `[cite_start]` / `[cite: 12, 13]` delimit claims grounded in an
 *   uploaded file; they become numbered citations of that file;
 * - links Gemini wrapped in `google.com/search?q=<url>` are unwrapped.
 */

import {
  CitationCollector,
  attachmentLine,
  citationsField,
  fencedCodeBlock,
  insertAt,
  isDocumentFileName,
  languageForFileName,
  locateSpanEnd,
  normalizeMarkdownLinks,
  safeInsertionPoint,
  type NormalizedTurn,
} from './markdown.js';
import { geminiTimestampToDate } from '../adapters/gemini/history-rpc.js';

/** Schema tag for a stored Gemini source capture. */
export const GEMINI_SOURCE_SCHEMA = 'gemini.batchexecute.hNvQHb/v1';

const at = (value: unknown, ...path: number[]): unknown => {
  let cur = value;
  for (const i of path) {
    if (!Array.isArray(cur)) return undefined;
    cur = cur[i];
  }
  return cur;
};
const str = (value: unknown): string | undefined =>
  typeof value === 'string' && value.length > 0 ? value : undefined;
const arr = (value: unknown): unknown[] => (Array.isArray(value) ? value : []);

/** An uploaded file named in a user prompt. */
interface GeminiUpload {
  name: string;
  mimeType?: string;
}

function parseUploads(prompt: unknown): GeminiUpload[] {
  const out: GeminiUpload[] = [];
  for (const group of arr(at(prompt, 0, 4))) {
    for (const file of arr(at(group, 4))) {
      const name = str(at(file, 2));
      if (name) out.push({ name, mimeType: str(at(file, 11)) });
    }
  }
  return out;
}

function renderUserTurn(exchange: unknown): { content: string; uploads: GeminiUpload[] } {
  const prompt = at(exchange, 2);
  const text = str(at(prompt, 0, 0)) ?? '';
  const uploads = parseUploads(prompt);
  // The prompt is the user's verbatim text; its line breaks are kept as typed.
  const lines = uploads.map(u => attachmentLine(u.name, [u.mimeType]));
  return { content: [text.trim(), ...lines].filter(Boolean).join('\n\n'), uploads };
}

function chosenCandidate(reply: unknown): unknown[] | undefined {
  const candidates = arr(at(reply, 0)).filter(Array.isArray) as unknown[][];
  const chosenId = str(at(reply, 3));
  return candidates.find(c => chosenId !== undefined && c[0] === chosenId) ?? candidates[0];
}

/** Inline the canvases a reply refers to by `immersive_entry_chip/N`. */
function renderCanvases(text: string, candidate: unknown[]): string {
  const canvases = arr(candidate[30]);
  return text.replace(
    /https?:\/\/googleusercontent\.com\/([a-z_]+)\/(\d+)/g,
    (_whole, kind: string, n: string) => {
      if (kind === 'immersive_entry_chip') {
        const canvas = canvases[Number(n)];
        const content = str(at(canvas, 4));
        if (content) {
          const fileName = str(at(canvas, 9)) ?? str(at(canvas, 0));
          const title = str(at(canvas, 2)) ?? fileName ?? 'Canvas';
          const body = isDocumentFileName(fileName)
            ? content.trim()
            : fencedCodeBlock(content, languageForFileName(fileName));
          return `\n\n**Canvas: ${title.trim()}**\n\n${body}\n\n`;
        }
        return '*[Canvas not included in the conversation history]*';
      }
      return `*[Gemini ${kind.replace(/_/g, ' ')} ${n}]*`;
    },
  );
}

/** Turn `[cite_start]…[cite: 3, 4]` file citations into numbered citations. */
function renderFileCitations(
  text: string,
  uploads: GeminiUpload[],
  collector: CitationCollector,
): string {
  const fileTitle =
    uploads.length === 1
      ? uploads[0].name
      : uploads.length > 1
        ? 'uploaded files'
        : 'uploaded file';
  return text
    .replace(/\[cite_start\]/g, '')
    .replace(/\[cite:\s*([\d,\s]+)\]/g, (_whole, refs: string) => {
      const indices = refs
        .split(',')
        .map(r => r.trim())
        .filter(Boolean)
        .map(ref => collector.add({ title: `${fileTitle}, passage ${ref}`, kind: 'file' }));
      return collector.markers(indices);
    });
}

/** Insert web citation markers after the spans Gemini grounded. */
function renderWebCitations(
  text: string,
  candidate: unknown[],
  collector: CitationCollector,
): string {
  const inserts: Array<{ pos: number; indices: number[] }> = [];
  for (const citation of arr(at(candidate, 2, 1))) {
    const span = at(citation, 0);
    const citedText = str(at(span, 0));
    const indices: number[] = [];
    for (const source of arr(at(citation, 2))) {
      const url = str(at(source, 0));
      if (!url) continue;
      indices.push(collector.add({ url, title: str(at(source, 1)), citedText }));
    }
    if (indices.length === 0) continue;
    const hint = typeof at(span, 1) === 'number' ? (at(span, 1) as number) : undefined;
    const end = citedText ? locateSpanEnd(text, citedText, hint) : undefined;
    if (end !== undefined) inserts.push({ pos: safeInsertionPoint(text, end), indices });
  }
  // Markers for spans that end at the same place are rendered together.
  const merged = new Map<number, number[]>();
  for (const { pos, indices } of inserts) merged.set(pos, [...(merged.get(pos) ?? []), ...indices]);
  return insertAt(
    text,
    [...merged].map(([pos, indices]) => ({ pos, str: collector.markers(indices) })),
  );
}

/** The model that produced a reply: its id (`gemini-…`), else the UI label. */
function replyModel(reply: unknown): string | undefined {
  return str(at(reply, 31)) ?? str(at(reply, 21));
}

/**
 * Normalize decoded `hNvQHb` pages (in fetch order) into turns, oldest first.
 *
 * @returns user/assistant turns, and the model of the newest reply
 */
export function parseGeminiConversationTurns(pages: readonly unknown[]): {
  turns: NormalizedTurn[];
  model?: string;
} {
  // Each page lists exchanges newest first, and later pages are older.
  const exchanges = pages.flatMap(page => arr(at(page, 0))).reverse();
  const turns: NormalizedTurn[] = [];
  let model: string | undefined;
  for (const exchange of exchanges) {
    if (!Array.isArray(exchange)) continue;
    const timestamp = geminiTimestampToDate(exchange[4])?.toISOString();
    const turnId = str(at(exchange, 0, 1));
    const user = renderUserTurn(exchange);
    if (user.content) turns.push({ role: 'user', content: user.content, timestamp, turnId });

    const reply = exchange[3];
    const candidate = chosenCandidate(reply);
    const markdown = candidate ? str(at(candidate, 1, 0)) : undefined;
    if (!candidate || !markdown) continue;
    const collector = new CitationCollector();
    let text = renderWebCitations(markdown, candidate, collector);
    text = renderFileCitations(text, user.uploads, collector);
    text = renderCanvases(text, candidate).replace(/\n{3,}/g, '\n\n');
    text = normalizeMarkdownLinks(text);
    const turnModel = replyModel(reply);
    if (turnModel) model = turnModel;
    turns.push({
      role: 'assistant',
      content: collector.finish(text),
      timestamp,
      turnId: str(candidate[0]) ?? turnId,
      ...(turnModel ? { model: turnModel } : {}),
      ...citationsField(collector),
    });
  }
  return { turns, model };
}
