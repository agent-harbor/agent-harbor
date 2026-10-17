/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Claude conversation turns from
 * `GET /api/organizations/{org}/chat_conversations/{id}?tree=True&rendering_mode=messages&render_all_tools=true`.
 *
 * With `tree=True` the response holds every branch (edited prompts,
 * regenerated replies); the branch the user last saw ends at
 * `current_leaf_message_uuid` and is followed through `parent_message_uuid`.
 * Each message carries typed `content` blocks, as in the Messages API
 * (https://docs.anthropic.com/en/api/messages):
 *
 * - `text` — Markdown; its `citations` give `start_index`/`end_index`
 *   (character offsets into that block's text) and the cited `url`/`title`;
 * - `thinking` — the model's reasoning, not part of the visible reply;
 * - `tool_use` / `tool_result` — tool calls (web search, artifacts, file
 *   creation…) and their results. Calls become one compact line; artifacts
 *   and created files are shown with their content, as the web app does;
 *   results are summarized by the citations that use them.
 *
 * Uploaded files appear on the user message as `attachments` (pasted or
 * extracted text) and `files` (uploads, images included).
 */

import {
  CitationCollector,
  attachmentLine,
  citationsField,
  fencedCodeBlock,
  formatByteSize,
  insertAt,
  languageForFileName,
  normalizeMarkdownLinks,
  safeInsertionPoint,
  type NormalizedTurn,
} from './markdown.js';

/** Schema tag for a stored Claude source capture. */
export const CLAUDE_SOURCE_SCHEMA = 'claude.chat_conversations.tree/v1';

type Json = Record<string, unknown>;

const obj = (v: unknown): Json | undefined =>
  v && typeof v === 'object' && !Array.isArray(v) ? (v as Json) : undefined;
const str = (v: unknown): string | undefined =>
  typeof v === 'string' && v.length > 0 ? v : undefined;
const arr = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);
const num = (v: unknown): number | undefined =>
  typeof v === 'number' && Number.isFinite(v) ? v : undefined;

/** Messages on the branch the user last saw, oldest first. */
function branchMessages(detail: Json): Json[] {
  const all = arr(detail.chat_messages)
    .map(obj)
    .filter((m): m is Json => m !== undefined);
  const byId = new Map(all.filter(m => str(m.uuid)).map(m => [m.uuid as string, m]));
  const leaf = str(detail.current_leaf_message_uuid);
  if (leaf && byId.has(leaf)) {
    const out: Json[] = [];
    const seen = new Set<string>();
    for (let id: string | undefined = leaf; id && byId.has(id) && !seen.has(id); ) {
      seen.add(id);
      const m = byId.get(id) as Json;
      out.push(m);
      id = str(m.parent_message_uuid);
    }
    return out.reverse();
  }
  return [...all].sort((a, b) => (num(a.index) ?? 0) - (num(b.index) ?? 0));
}

/**
 * Map a code-point offset (the API counts characters as Python does) to a
 * JavaScript string index (UTF-16 code units).
 */
function codePointToIndex(text: string, offset: number): number {
  let index = 0;
  for (let cp = 0; cp < offset && index < text.length; cp++) {
    index += (text.codePointAt(index) ?? 0) > 0xffff ? 2 : 1;
  }
  return index;
}

/** A text block with citation markers after each cited range. */
function renderTextBlock(block: Json, collector: CitationCollector): string {
  const text = str(block.text) ?? '';
  const byEnd = new Map<number, number[]>();
  for (const c of arr(block.citations)) {
    const citation = obj(c);
    if (!citation) continue;
    const meta = obj(citation.metadata);
    const sources = [
      { url: str(citation.url), title: str(citation.title) },
      ...arr(citation.sources).map(s => ({ url: str(obj(s)?.url), title: str(obj(s)?.title) })),
    ].filter((s): s is { url: string; title: string | undefined } => Boolean(s.url));
    const start = num(citation.start_index);
    const end = num(citation.end_index);
    const citedText =
      start !== undefined && end !== undefined
        ? text.slice(codePointToIndex(text, start), codePointToIndex(text, end)).trim() || undefined
        : undefined;
    // A citation of an uploaded document has no URL; name the document.
    const indices = sources.length
      ? [...new Set(sources.map(s => s.url))].map(url =>
          collector.add({
            url,
            title: sources.find(s => s.url === url)?.title ?? str(meta?.site_name),
            citedText,
          }),
        )
      : [
          collector.add({
            title: str(citation.title) ?? 'uploaded document',
            kind: 'file',
            citedText,
          }),
        ];
    if (end === undefined) continue;
    const pos = safeInsertionPoint(text, codePointToIndex(text, end));
    byEnd.set(pos, [...(byEnd.get(pos) ?? []), ...indices]);
  }
  const withMarkers = insertAt(
    text,
    [...byEnd].map(([pos, indices]) => ({ pos, str: collector.markers(indices) })),
  );
  return normalizeMarkdownLinks(withMarkers);
}

/** Fence language for an artifact's MIME-like type. */
function artifactLanguage(type: string | undefined, language: string | undefined): string {
  if (language) return language;
  switch (type) {
    case 'text/html':
      return 'html';
    case 'image/svg+xml':
      return 'svg';
    case 'application/vnd.ant.mermaid':
      return 'mermaid';
    case 'application/vnd.ant.react':
      return 'jsx';
    default:
      return '';
  }
}

/**
 * One `tool_use` block: a compact line for most tools (`compact`), or the
 * content the web app shows for artifacts and created files (`block`).
 */
function renderToolUse(block: Json): { compact: string } | { block: string } {
  const name = str(block.name) ?? 'tool';
  const input = obj(block.input) ?? {};
  switch (name) {
    case 'artifacts': {
      const title = str(input.title) ?? 'Artifact';
      const command = str(input.command) ?? 'create';
      const content = str(input.content);
      if ((command === 'create' || command === 'rewrite') && content) {
        const type = str(input.type);
        const body =
          type === 'text/markdown' || type === 'text/plain'
            ? content.trim()
            : fencedCodeBlock(content, artifactLanguage(type, str(input.language)));
        return { block: `**Artifact: ${title}**\n\n${body}` };
      }
      return { compact: `artifact ${command === 'update' ? 'updated' : command}: ${title}` };
    }
    case 'create_file': {
      const path = str(input.path) ?? 'file';
      const description = str(input.description);
      const text = str(input.file_text);
      const head = `*Created file \`${path}\`${description ? ` — ${description}` : ''}*`;
      return {
        block: text ? `${head}\n\n${fencedCodeBlock(text, languageForFileName(path))}` : head,
      };
    }
    case 'web_search':
      return { compact: `searched the web: "${str(input.query) ?? ''}"` };
    case 'web_fetch':
      return { compact: `fetched ${str(input.url) ?? 'a web page'}` };
    default: {
      const label = str(block.message);
      return { compact: `\`${name}\`${label ? ` — ${label}` : ''}` };
    }
  }
}

/** Uploaded files and pasted texts of a user message. */
function attachmentLines(message: Json): string[] {
  const lines: string[] = [];
  for (const a of arr(message.attachments).map(obj)) {
    if (!a) continue;
    lines.push(
      attachmentLine(str(a.file_name) ?? 'pasted text', [
        str(a.file_type),
        formatByteSize(num(a.file_size)),
      ]),
    );
  }
  const files = [...arr(message.files), ...arr(message.files_v2)].map(obj);
  const seen = new Set<string>();
  for (const f of files) {
    if (!f) continue;
    const name = str(f.file_name) ?? 'unnamed file';
    const key = str(f.file_uuid) ?? str(f.uuid) ?? name;
    if (seen.has(key)) continue;
    seen.add(key);
    lines.push(
      f.file_kind === 'image'
        ? `*Image: ${name.replace(/[*_[\]]/g, '\\$&')}*`
        : attachmentLine(name, [formatByteSize(num(f.size_bytes))]),
    );
  }
  return lines;
}

/**
 * Normalize a Claude conversation into turns.
 *
 * @returns turns oldest first, and the conversation's model
 */
export function parseClaudeConversation(detail: unknown): {
  turns: NormalizedTurn[];
  model?: string;
} {
  const conv = obj(detail);
  if (!conv) return { turns: [] };
  const model = str(conv.model);
  const turns: NormalizedTurn[] = [];
  for (const message of branchMessages(conv)) {
    const role = message.sender === 'human' ? 'user' : 'assistant';
    const collector = new CitationCollector();
    const parts: string[] = [];
    const blocks = arr(message.content)
      .map(obj)
      .filter((b): b is Json => b !== undefined);
    // Consecutive compact tool calls render as one list, like the web app's
    // collapsed tool rows.
    const toolLines: string[] = [];
    const pushTools = () => {
      if (toolLines.length === 0) return;
      parts.push(`*Tool calls:*\n${toolLines.map(l => `- ${l}`).join('\n')}`);
      toolLines.length = 0;
    };
    let previousText: Json | undefined;
    for (const block of blocks) {
      if (block.type !== 'text') previousText = undefined;
      switch (block.type) {
        case 'text': {
          // Whitespace between two cited blocks is part of the text; on its
          // own it is nothing.
          if (!str(block.text)?.trim() && !previousText) break;
          pushTools();
          const rendered = renderTextBlock(block, collector);
          // Adjacent text blocks are one text the API split around its
          // citations; they are concatenated exactly as they are
          // (https://docs.anthropic.com/en/docs/build-with-claude/citations).
          if (previousText) {
            parts[parts.length - 1] += rendered;
          } else {
            parts.push(rendered);
          }
          previousText = block;
          break;
        }
        case 'tool_use': {
          const rendered = renderToolUse(block);
          if ('compact' in rendered) {
            toolLines.push(rendered.compact);
          } else {
            pushTools();
            parts.push(rendered.block);
          }
          break;
        }
        default:
          // thinking, tool_result, token_budget: not part of the visible reply
          break;
      }
    }
    pushTools();
    if (blocks.length === 0 && str(message.text)) parts.push(message.text as string);
    if (role === 'user') parts.push(...attachmentLines(message));
    const content = collector.finish(parts.filter(p => p.trim()).join('\n\n'));
    if (!content) continue;
    turns.push({
      role,
      content,
      timestamp: str(message.created_at) ?? str(message.updated_at),
      turnId: str(message.uuid),
      ...(role === 'assistant' && model ? { model } : {}),
      ...citationsField(collector),
    });
  }
  return { turns, model };
}
