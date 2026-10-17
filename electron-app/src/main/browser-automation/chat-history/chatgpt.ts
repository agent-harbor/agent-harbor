/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * ChatGPT conversation turns from `GET /backend-api/conversation/{id}`.
 *
 * The conversation is a tree of nodes (`mapping`); the branch the user last
 * saw ends at `current_node`. Each node's `message` has an author role, a
 * `recipient` (`all` for text shown to the user, a tool name for tool calls)
 * and typed `content`. Assistant text marks its citations with private-use
 * characters, e.g. `U+E200 cite U+E202 turn0search3 U+E202 turn0news1 U+E201`
 * (older replies use `【3†source】`). `metadata.content_references` lists every
 * such marker as `matched_text` together with what it stands for: the cited
 * web pages (`grouped_webpages`), an uploaded file (`file`), an inline link
 * (`url`), a sources footer (`sources_footnote`), product carousels and so on.
 * Each marker is replaced by its rendering; markers no reference explains are
 * removed so no raw private-use characters reach the stored Markdown.
 *
 * One user prompt can be answered by several assistant and tool messages (a
 * search call, code execution, a canvas edit, the final text); they are merged
 * into one assistant turn, as the web app shows them.
 */

import {
  CitationCollector,
  attachmentLine,
  citationsField,
  fencedCodeBlock,
  formatByteSize,
  isDocumentFileName,
  markdownLink,
  normalizeMarkdownLinks,
  type NormalizedTurn,
} from './markdown.js';

/** Schema tag for a stored ChatGPT source capture. */
export const CHATGPT_SOURCE_SCHEMA = 'chatgpt.backend-api.conversation/v1';

type Json = Record<string, unknown>;

const obj = (v: unknown): Json | undefined =>
  v && typeof v === 'object' && !Array.isArray(v) ? (v as Json) : undefined;
const str = (v: unknown): string | undefined =>
  typeof v === 'string' && v.length > 0 ? v : undefined;
const arr = (v: unknown): unknown[] => (Array.isArray(v) ? v : []);

/** Seconds (or milliseconds) since the epoch, or an ISO string, to ISO 8601. */
export function chatGptTimeToIso(value: unknown): string | undefined {
  if (typeof value === 'number' && Number.isFinite(value) && value > 0) {
    return new Date(value > 1e11 ? value : value * 1000).toISOString();
  }
  if (typeof value === 'string' && value.trim()) {
    const d = new Date(value);
    if (!Number.isNaN(d.getTime())) return d.toISOString();
  }
  return undefined;
}

/** Messages on the branch ending at `current_node`, root first. */
function orderedMessages(detail: Json): Json[] {
  const mapping = obj(detail.mapping) ?? {};
  const out: Json[] = [];
  const current = str(detail.current_node);
  if (current && obj(mapping[current])) {
    const visited = new Set<string>();
    for (let id: string | undefined = current; id && !visited.has(id); ) {
      visited.add(id);
      const node = obj(mapping[id]);
      if (!node) break;
      const message = obj(node.message);
      if (message) out.push(message);
      id = str(node.parent);
    }
    return out.reverse();
  }
  const all = Object.values(mapping)
    .map(n => obj(obj(n)?.message))
    .filter((m): m is Json => m !== undefined);
  return all.sort((a, b) => Number(a.create_time ?? 0) - Number(b.create_time ?? 0));
}

/** Web sources of a reference (`items` with their `supporting_websites`). */
function referenceSources(ref: Json): Array<{ url: string; title?: string }> {
  const out: Array<{ url: string; title?: string }> = [];
  const push = (v: unknown) => {
    const o = obj(v);
    const url = str(o?.url);
    if (url) out.push({ url, title: str(o?.title) });
  };
  for (const item of arr(ref.items)) {
    push(item);
    for (const s of arr(obj(item)?.supporting_websites)) push(s);
  }
  push(ref.item);
  if (str(ref.url)) push(ref);
  for (const s of arr(ref.sources)) push(s);
  return out;
}

/** Render one `content_references` entry in place of its marker. */
function renderReference(ref: Json, collector: CitationCollector): string {
  const type = str(ref.type) ?? '';
  const alt = str(ref.alt);
  switch (type) {
    case 'hidden':
    case 'dil': // an interactive widget (e.g. "track this"), not content
      return '';
    case 'sources_footnote':
      // The web app's closing source list; the sources join this turn's list.
      for (const s of referenceSources(ref)) collector.add(s);
      return '';
    case 'url': {
      // An inline link the model wrote, not a citation.
      const src = referenceSources(ref)[0];
      if (src) return markdownLink(str(ref.title) ?? src.title ?? src.url, src.url);
      return alt ?? '';
    }
    case 'file': {
      const name = str(ref.name) ?? 'uploaded file';
      return collector.markers([collector.add({ title: name, kind: 'file' })]);
    }
    case 'products':
    case 'product_entity': {
      const names = arr(obj(safeJson(stripMarkerPrefix(str(ref.matched_text))))?.selections)
        .map(sel => str(arr(sel)[1]))
        .filter((n): n is string => Boolean(n));
      if (names.length > 0) return `\n\n${names.map(n => `- ${n}`).join('\n')}\n\n`;
      return alt ?? '';
    }
    case 'image_group':
    case 'image_v2': {
      const images = arr(ref.images)
        .map(obj)
        .filter((o): o is Json => o !== undefined)
        .map(o => ({ url: str(o.content_url) ?? str(o.url), title: str(o.title) ?? 'image' }))
        .filter((i): i is { url: string; title: string } => Boolean(i.url));
      if (images.length > 0) {
        return `\n\n${images.map(i => `![${i.title.replace(/[[\]]/g, '')}](${i.url})`).join('\n')}\n\n`;
      }
      return alt ?? '';
    }
    default: {
      const sources = referenceSources(ref);
      if (sources.length > 0) {
        const indices = sources.map(s => collector.add(s));
        return collector.markers(indices);
      }
      if (alt) return alt;
      // A navigation list or entity without links still names something.
      const title = str(ref.title) ?? str(ref.name);
      return title ? `*${title}*` : '';
    }
  }
}

function safeJson(text: string | undefined): unknown {
  if (!text) return undefined;
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

/** `products{…}` → `{…}` (the marker name precedes the JSON argument). */
function stripMarkerPrefix(text: string | undefined): string | undefined {
  if (!text) return undefined;
  const plain = text.replace(/[-]/g, '');
  const brace = plain.indexOf('{');
  return brace >= 0 ? plain.slice(brace) : plain;
}

/** Remove citation markers no content reference accounted for. */
export function stripChatGptMarkers(text: string): string {
  return text
    .replace(/(\w+)([^]*)/g, (_whole, kind: string, arg: string) => {
      if (kind === 'entity') {
        // `["people", "Display Name", …]`: keep the display name.
        const parts = arr(safeJson(arg));
        return str(parts[1]) ?? '';
      }
      return '';
    })
    .replace(/【\d*†?[^】]{0,80}】/g, '')
    .replace(/[-]/g, '');
}

/** Replace each `content_references` marker in `text` by its rendering. */
export function renderChatGptText(
  text: string,
  references: readonly unknown[],
  collector: CitationCollector,
): string {
  const refs = references
    .map(obj)
    .filter((r): r is Json => r !== undefined && typeof r.matched_text === 'string')
    .sort((a, b) => Number(a.start_idx ?? 0) - Number(b.start_idx ?? 0));
  let out = '';
  let cursor = 0;
  for (const ref of refs) {
    const matched = ref.matched_text as string;
    if (!matched.trim()) {
      // A whitespace-only marker (the `sources_footnote` footer) cannot be
      // located by search; it renders as nothing, so only its sources count.
      renderReference(ref, collector);
      continue;
    }
    // Offsets are reported, but the markers are searched for: a marker is
    // unique enough, and offsets disagree with JavaScript string indices
    // whenever the text holds characters outside the BMP.
    const at = text.indexOf(matched, cursor);
    if (at < 0) {
      // Some sources lists repeat a marker already replaced; register their
      // sources anyway so nothing cited is lost.
      renderReference(ref, collector);
      continue;
    }
    out += text.slice(cursor, at) + renderReference(ref, collector);
    cursor = at + matched.length;
  }
  out += text.slice(cursor);
  return normalizeMarkdownLinks(stripChatGptMarkers(out)).replace(/\n{3,}/g, '\n\n');
}

/** Text parts of a message's content (strings and `{text}` parts). */
function textParts(content: Json): string {
  if (typeof content.text === 'string') return content.text;
  return arr(content.parts)
    .map(p => (typeof p === 'string' ? p : (str(obj(p)?.text) ?? '')))
    .filter(Boolean)
    .join('\n');
}

/** Attachments of a user message: one line per file, images included. */
function attachmentLines(message: Json): string[] {
  const metadata = obj(message.metadata) ?? {};
  return arr(metadata.attachments)
    .map(obj)
    .filter((a): a is Json => a !== undefined)
    .map(a => {
      const mime = str(a.mime_type) ?? str(a.mimeType);
      const name = str(a.name) ?? 'unnamed file';
      const size = typeof a.size === 'number' ? formatByteSize(a.size) : undefined;
      return mime?.startsWith('image/')
        ? `*Image: ${name.replace(/[*_[\]]/g, '\\$&')}*`
        : attachmentLine(name, [mime, size]);
    });
}

/** Images inside multimodal content (asset pointers are private, so placeholders). */
function imagePlaceholders(
  content: Json,
  attachedNames: Set<string>,
  generated: boolean,
): string[] {
  const out: string[] = [];
  for (const part of arr(content.parts)) {
    const p = obj(part);
    if (!p || p.content_type !== 'image_asset_pointer') continue;
    const meta = obj(p.metadata);
    const prompt = str(obj(meta?.dalle)?.prompt) ?? str(obj(meta?.generation)?.prompt);
    if (generated) {
      out.push(`*Generated image${prompt ? `: ${prompt.replace(/\s+/g, ' ').trim()}` : ''}*`);
    } else if (attachedNames.size === 0) {
      out.push('*Image attached*');
    }
  }
  return out;
}

/**
 * Tool activity between two pieces of visible text, summarized as one line.
 *
 * Reasoning models issue dozens of searches and code runs per reply; the web
 * app folds them into its "thinking" panel. The stored Markdown keeps a
 * compact account (which tools, which queries); the calls and their outputs
 * remain in full in the source capture.
 */
class ToolActivity {
  private readonly queries: string[] = [];
  private searches = 0;
  private codeRuns = 0;
  private readonly others = new Map<string, number>();

  /** Record one assistant message addressed to a tool. */
  addCall(message: Json, content: Json): void {
    const recipient = str(message.recipient) ?? 'tool';
    const metadata = obj(message.metadata) ?? {};
    const args = obj(safeJson(textParts(content)));
    const queries = [
      ...arr(metadata.search_queries).map(q => str(obj(q)?.q) ?? str(q)),
      ...arr(args?.search_query).map(q => str(obj(q)?.q)),
      ...arr(args?.queries).map(q => str(q)),
      str(args?.query),
      str(args?.q),
    ].filter((q): q is string => Boolean(q));
    if (
      recipient === 'web' ||
      recipient.startsWith('web.') ||
      recipient === 'browser' ||
      queries.length > 0
    ) {
      this.searches++;
      for (const q of queries) if (!this.queries.includes(q)) this.queries.push(q);
    } else if (recipient === 'python' || recipient.startsWith('container.')) {
      this.codeRuns++;
    } else {
      this.others.set(recipient, (this.others.get(recipient) ?? 0) + 1);
    }
  }

  /** The summary line, or `undefined` when nothing was recorded; resets. */
  take(): string | undefined {
    const parts: string[] = [];
    if (this.searches > 0) {
      const shown = this.queries.slice(0, 5).map(q => `"${q.replace(/\s+/g, ' ').trim()}"`);
      const more =
        this.queries.length > shown.length ? `, +${this.queries.length - shown.length} more` : '';
      parts.push(
        shown.length > 0 ? `searched the web (${shown.join(', ')}${more})` : 'searched the web',
      );
    }
    if (this.codeRuns > 0) parts.push(`ran code${this.codeRuns > 1 ? ` ${this.codeRuns}×` : ''}`);
    for (const [name, count] of this.others)
      parts.push(`used \`${name}\`${count > 1 ? ` ${count}×` : ''}`);
    this.queries.length = 0;
    this.searches = 0;
    this.codeRuns = 0;
    this.others.clear();
    return parts.length > 0 ? `*Tools: ${parts.join('; ')}*` : undefined;
  }
}

/** Canvas (`canmore`) calls: the created document, or a note about the edit. */
function renderCanvas(recipient: string, text: string): string {
  const args = obj(safeJson(text));
  if (recipient === 'canmore.create_textdoc' && args) {
    const name = str(args.name) ?? 'Canvas';
    const type = str(args.type) ?? 'document';
    const body = str(args.content) ?? '';
    const language = type.startsWith('code/') ? type.slice(5) : '';
    const rendered =
      type === 'document' || (isDocumentFileName(name) && !language)
        ? body.trim()
        : fencedCodeBlock(body, language);
    return `**Canvas: ${name}**\n\n${rendered}`;
  }
  if (recipient === 'canmore.update_textdoc' && args) {
    const updates = arr(args.updates)
      .map(obj)
      .filter((u): u is Json => u !== undefined);
    if (updates.length === 1 && updates[0].pattern === '.*' && str(updates[0].replacement)) {
      return `**Canvas (rewritten)**\n\n${(updates[0].replacement as string).trim()}`;
    }
    return `*Canvas edited (${updates.length} change${updates.length === 1 ? '' : 's'})*`;
  }
  if (recipient === 'canmore.comment_textdoc') return '*Canvas comments added*';
  return `*Tool call: \`${recipient}\`*`;
}

/**
 * Normalize a ChatGPT conversation into turns.
 *
 * @returns turns oldest first, and the model of the newest reply
 */
export function parseChatGptConversation(detail: unknown): {
  turns: NormalizedTurn[];
  model?: string;
} {
  const conv = obj(detail);
  if (!conv) return { turns: [] };
  const turns: NormalizedTurn[] = [];
  let model = str(conv.default_model_slug);

  let pending:
    | {
        parts: string[];
        collector: CitationCollector;
        tools: ToolActivity;
        timestamp?: string;
        turnId?: string;
        model?: string;
      }
    | undefined;
  /** Close the current run of tool activity with its summary line. */
  const pushTools = () => {
    const line = pending?.tools.take();
    if (line) pending?.parts.push(line);
  };
  const flush = () => {
    if (!pending) return;
    pushTools();
    const content = pending.collector.finish(pending.parts.filter(p => p.trim()).join('\n\n'));
    if (content) {
      turns.push({
        role: 'assistant',
        content,
        timestamp: pending.timestamp,
        turnId: pending.turnId,
        ...(pending.model ? { model: pending.model } : {}),
        ...citationsField(pending.collector),
      });
    }
    pending = undefined;
  };
  const assistantTurn = (message: Json) => {
    pending ??= { parts: [], collector: new CitationCollector(), tools: new ToolActivity() };
    pending.timestamp ??= chatGptTimeToIso(message.create_time);
    // The id of the final text message identifies the turn.
    if (message.recipient === 'all' || !pending.turnId)
      pending.turnId = str(message.id) ?? pending.turnId;
    return pending;
  };

  for (const message of orderedMessages(conv)) {
    const metadata = obj(message.metadata) ?? {};
    if (metadata.is_visually_hidden_from_conversation) continue;
    const role = str(obj(message.author)?.role);
    const content = obj(message.content) ?? {};
    const type = str(content.content_type) ?? '';

    if (role === 'user') {
      if (type !== 'text' && type !== 'multimodal_text') continue;
      flush();
      const lines = attachmentLines(message);
      const names = new Set(lines);
      const parts = [
        textParts(content).trim(),
        ...imagePlaceholders(content, names, false),
        ...lines,
      ].filter(Boolean);
      if (parts.length === 0) continue;
      turns.push({
        role: 'user',
        content: parts.join('\n\n'),
        timestamp: chatGptTimeToIso(message.create_time),
        turnId: str(message.id),
      });
      continue;
    }

    if (role === 'assistant') {
      // Reasoning (`thoughts`, `reasoning_recap`) and the model's private
      // memory are not part of the visible reply.
      if (type === 'thoughts' || type === 'reasoning_recap' || type === 'model_editable_context') {
        continue;
      }
      const recipient = str(message.recipient) ?? 'all';
      const turn = assistantTurn(message);
      const slug = str(metadata.model_slug);
      if (slug) {
        turn.model = slug;
        model = slug;
      }
      if (recipient.startsWith('canmore.')) {
        // A canvas is part of what the user sees: keep its content.
        pushTools();
        turn.parts.push(renderCanvas(recipient, textParts(content)));
        continue;
      }
      if (recipient !== 'all') {
        turn.tools.addCall(message, content);
        continue;
      }
      const text = textParts(content);
      if (text.trim()) {
        pushTools();
        turn.parts.push(renderChatGptText(text, arr(metadata.content_references), turn.collector));
      }
      continue;
    }

    if (role === 'tool') {
      // Tool results (search pages, execution output) are summarized by the
      // tool line and the citations; generated images are shown.
      if (type === 'multimodal_text') {
        const images = imagePlaceholders(content, new Set(), true);
        if (images.length > 0) {
          const turn = assistantTurn(message);
          pushTools();
          turn.parts.push(...images);
        }
      }
    }
  }
  flush();
  return { turns, model };
}
