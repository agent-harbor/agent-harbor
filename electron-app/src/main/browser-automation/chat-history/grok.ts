/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Grok conversation turns from `GET /rest/app-chat/conversations/{id}/response-node`
 * and `POST /rest/app-chat/conversations/{id}/load-responses`.
 *
 * `response-node` lists the conversation's response ids with their parents
 * (all branches); `load-responses` returns the responses. A reply's Markdown
 * marks citations with tags such as
 * `<grok:render card_id="3f2a" card_type="citation_card" type="render_inline_citation">…</grok:render>`;
 * the card id resolves through `cardAttachmentsJson` (one JSON object string
 * per card, with the cited `url`), and the title comes from the matching
 * `webSearchResults` entry. Search results the reply did not cite inline are
 * listed among its sources too, as the web app's sources panel does.
 */

import {
  CitationCollector,
  attachmentLine,
  citationsField,
  normalizeMarkdownLinks,
  type NormalizedTurn,
} from './markdown.js';

/** Schema tag for a stored Grok source capture. */
export const GROK_SOURCE_SCHEMA = 'grok.app-chat.load-responses/v1';

type Json = Record<string, unknown>;

const obj = (v: unknown): Json | undefined =>
  v && typeof v === 'object' && !Array.isArray(v) ? (v as Json) : undefined;
const str = (v: unknown): string | undefined =>
  typeof v === 'string' && v.length > 0 ? v : undefined;
const arr = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);

function parseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** Responses on the newest branch, oldest first. */
function branchResponses(responses: Json[], responseNode: Json | undefined): Json[] {
  const byId = new Map(
    responses.filter(r => str(r.responseId)).map(r => [r.responseId as string, r]),
  );
  const parentOf = new Map<string, string>();
  for (const n of arr(responseNode?.responseNodes).map(obj)) {
    const id = str(n?.responseId);
    const parent = str(n?.parentResponseId);
    if (id && parent) parentOf.set(id, parent);
  }
  for (const r of responses) {
    const id = str(r.responseId);
    const parent = str(r.parentResponseId);
    if (id && parent && !parentOf.has(id)) parentOf.set(id, parent);
  }
  const byTime = [...responses].sort((a, b) =>
    String(a.createTime ?? '').localeCompare(String(b.createTime ?? '')),
  );
  if (parentOf.size === 0) return byTime;
  // Follow the newest response back to the root.
  const newest = byTime[byTime.length - 1];
  const out: Json[] = [];
  const seen = new Set<string>();
  for (
    let id = str(newest?.responseId);
    id && byId.has(id) && !seen.has(id);
    id = parentOf.get(id)
  ) {
    seen.add(id);
    out.push(byId.get(id) as Json);
  }
  return out.length > 1 ? out.reverse() : byTime;
}

/** Replace `<grok:render>` tags by citation markers (or images). */
function renderMessage(response: Json, collector: CitationCollector): string {
  const message = str(response.message) ?? '';
  const cards = new Map<string, Json>();
  for (const raw of arr(response.cardAttachmentsJson)) {
    const card = obj(typeof raw === 'string' ? parseJson(raw) : raw);
    const id = str(card?.id);
    if (card && id) cards.set(id, card);
  }
  const results = arr(response.webSearchResults)
    .map(obj)
    .filter((r): r is Json => r !== undefined);
  const titleFor = (url: string) => str(results.find(r => r.url === url)?.title);

  const rendered = message.replace(
    /<grok:render\b([^>]*)>([\s\S]*?)<\/grok:render>/g,
    (_whole, attrs: string, inner: string) => {
      const attr = (name: string) => new RegExp(`${name}="([^"]*)"`).exec(attrs)?.[1];
      const card = cards.get(attr('card_id') ?? '');
      const url = str(card?.url);
      const type = attr('type') ?? str(card?.type) ?? '';
      if (url && /image/i.test(type)) {
        return `![${(str(card?.title) ?? 'image').replace(/[[\]]/g, '')}](${url})`;
      }
      if (url)
        return collector.markers([
          collector.add({ url, title: str(card?.title) ?? titleFor(url) }),
        ]);
      // An inline citation without a card names a search result by position.
      const citationId = /<argument name="citation_id">\s*(\d+)\s*<\/argument>/.exec(inner)?.[1];
      const result = citationId !== undefined ? results[Number(citationId)] : undefined;
      const resultUrl = str(result?.url);
      if (resultUrl)
        return collector.markers([collector.add({ url: resultUrl, title: str(result?.title) })]);
      return '';
    },
  );
  for (const r of results) {
    const url = str(r.url);
    if (url) collector.add({ url, title: str(r.title) });
  }
  for (const post of arr(response.xposts).map(obj)) {
    const user = str(post?.username);
    const id = str(post?.postId) ?? str(post?.id);
    if (user && id) {
      collector.add({
        url: `https://x.com/${user}/status/${id}`,
        title: `@${user} on X`,
        kind: 'post',
      });
    }
  }
  return normalizeMarkdownLinks(rendered).replace(/\n{3,}/g, '\n\n');
}

function attachmentLines(response: Json): string[] {
  const lines: string[] = [];
  for (const meta of arr(response.fileAttachmentsMetadata).map(obj)) {
    const name = str(meta?.fileName);
    if (name) lines.push(attachmentLine(name, [str(meta?.fileMimeType)]));
  }
  for (const _ of arr(response.imageAttachments)) lines.push('*Image attached*');
  for (const _ of arr(response.generatedImageUrls)) lines.push('*Generated image*');
  return lines;
}

/**
 * Normalize Grok responses into turns.
 *
 * @param loadResponses - the `load-responses` body (`{ responses: […] }`)
 * @param responseNode - the `response-node` body (`{ responseNodes: […] }`)
 * @returns turns oldest first, and the model of the newest reply
 */
export function parseGrokConversation(
  loadResponses: unknown,
  responseNode?: unknown,
): { turns: NormalizedTurn[]; model?: string } {
  const responses = arr(obj(loadResponses)?.responses)
    .map(obj)
    .filter((r): r is Json => r !== undefined);
  const turns: NormalizedTurn[] = [];
  let model: string | undefined;
  for (const response of branchResponses(responses, obj(responseNode))) {
    const sender = (str(response.sender) ?? '').toLowerCase();
    const role = sender === 'human' || sender === 'user' ? 'user' : 'assistant';
    const collector = new CitationCollector();
    const text =
      role === 'user' ? (str(response.message) ?? '') : renderMessage(response, collector);
    const content = collector.finish(
      [text.trim(), ...attachmentLines(response)].filter(Boolean).join('\n\n'),
    );
    if (!content) continue;
    const turnModel = role === 'assistant' ? str(response.model) : undefined;
    if (turnModel) model = turnModel;
    turns.push({
      role,
      content,
      timestamp: str(response.createTime),
      turnId: str(response.responseId),
      ...(turnModel ? { model: turnModel } : {}),
      ...citationsField(collector),
    });
  }
  return { turns, model };
}
