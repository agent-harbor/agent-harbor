/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Gemini conversation history via the web app's own RPCs.
 *
 * Gemini's sidebar renders no dates, so DOM scraping cannot tell when a
 * conversation happened. The web app itself loads its history through the
 * Google `batchexecute` endpoint (`/_/BardChatUi/data/batchexecute`), and two
 * of its RPCs carry the times we need:
 *
 * - `MaZiqc` lists conversations. Each row is
 *   `[conversationId, title, …, [unixSeconds, nanos] (index 5), …]`, where the
 *   timestamp is the conversation's last activity — it equals the newest
 *   turn's time, and the sidebar is ordered by it. The response is
 *   `[?, nextPageToken, rows]`.
 * - `hNvQHb` reads one conversation. Its response is `[exchanges,
 *   nextPageToken, …]`, exchanges newest first, each with its
 *   `[unixSeconds, nanos]` time at index 4. An exchange is one user prompt and
 *   the model's reply. The same response carries each reply's Markdown and
 *   grounding citations; `chat-history/gemini.ts` turns it into chat turns.
 *
 * These are undocumented internal endpoints, so every parser here is
 * defensive: an unexpected shape yields "no data", never an exception, and the
 * caller falls back to the sidebar's recency order. The request is made from
 * inside the signed-in page (same origin, the page's cookies and its
 * `WIZ_global_data` XSRF token), exactly as the web app makes it.
 *
 * Wire format reference (`)]}'` prefix, length-prefixed `wrb.fr` chunks):
 * https://kovatch.medium.com/deciphering-google-batchexecute-74991e4e446c
 */

import type { Frame } from 'playwright';
import type { ChatSummary } from '../types.js';

/** One conversation from the `MaZiqc` listing. */
export interface GeminiConversationListItem {
  /** Conversation id as Gemini spells it (`c_…`). */
  id: string;
  title?: string;
  /** Last activity time. */
  updatedAt?: Date;
}

/** One parsed page of a `MaZiqc` or `hNvQHb` response. */
interface Page<T> {
  items: T[];
  nextPageToken?: string;
}

/** The `MaZiqc` filter argument the web app sends for the Recents list. */
const LIST_FILTER = [0, null, 1];
/** Rows per `MaZiqc` page; the web app asks for 13, the server honours more. */
const LIST_PAGE_SIZE = 100;
/** Exchanges per `hNvQHb` page; one page covers almost every conversation. */
const READ_PAGE_SIZE = 1000;
/** Upper bound on pages followed, so a looping token cannot spin forever. */
const MAX_PAGES = 50;

/**
 * Extract the decoded payload of `rpcId` from a `batchexecute` response body.
 *
 * Each chunk is one JSON array on its own line (JSON never contains a raw
 * newline), preceded by a length line; the payload is a JSON string inside a
 * `["wrb.fr", rpcId, payloadJson, …]` envelope.
 *
 * @returns the decoded payload, or `undefined` if the response holds no
 *   (parseable) payload for `rpcId`
 */
export function parseBatchExecuteResponse(body: string, rpcId: string): unknown {
  for (const line of body.split('\n')) {
    const trimmed = line.trim();
    if (!trimmed.startsWith('[')) continue;
    let chunk: unknown;
    try {
      chunk = JSON.parse(trimmed);
    } catch {
      continue;
    }
    if (!Array.isArray(chunk)) continue;
    for (const entry of chunk) {
      if (!Array.isArray(entry) || entry[0] !== 'wrb.fr' || entry[1] !== rpcId) continue;
      if (typeof entry[2] !== 'string') return undefined;
      try {
        return JSON.parse(entry[2]);
      } catch {
        return undefined;
      }
    }
  }
  return undefined;
}

/**
 * Convert a protobuf-style `[unixSeconds, nanos]` pair to a `Date`.
 *
 * Rejects anything outside 2000–2100 so a stray integer pair elsewhere in the
 * payload is never mistaken for a time.
 */
export function geminiTimestampToDate(value: unknown): Date | undefined {
  if (!Array.isArray(value) || typeof value[0] !== 'number') return undefined;
  const seconds = value[0];
  const nanos = typeof value[1] === 'number' && Number.isFinite(value[1]) ? value[1] : 0;
  if (!Number.isFinite(seconds) || seconds < 946684800 || seconds > 4102444800) {
    return undefined;
  }
  return new Date(seconds * 1000 + Math.floor(nanos / 1e6));
}

function pageToken(value: unknown): string | undefined {
  return typeof value === 'string' && value.length > 0 ? value : undefined;
}

/** Parse a decoded `MaZiqc` payload. */
export function parseGeminiConversationList(payload: unknown): Page<GeminiConversationListItem> {
  if (!Array.isArray(payload)) return { items: [] };
  const rows = Array.isArray(payload[2]) ? payload[2] : [];
  const items: GeminiConversationListItem[] = [];
  for (const row of rows) {
    if (!Array.isArray(row) || typeof row[0] !== 'string' || !row[0]) continue;
    items.push({
      id: row[0],
      title: typeof row[1] === 'string' && row[1].trim() ? row[1].trim() : undefined,
      updatedAt: geminiTimestampToDate(row[5]),
    });
  }
  return { items, nextPageToken: pageToken(payload[1]) };
}

/** Parse a decoded `hNvQHb` payload into exchange times, as served (newest first). */
export function parseGeminiConversationExchangeTimes(payload: unknown): Page<Date | undefined> {
  if (!Array.isArray(payload) || !Array.isArray(payload[0])) return { items: [] };
  const items = payload[0].map(exchange =>
    Array.isArray(exchange) ? geminiTimestampToDate(exchange[4]) : undefined,
  );
  return { items, nextPageToken: pageToken(payload[1]) };
}

/** Gemini ids appear both bare and `c_`-prefixed; stored rows use the bare form. */
export function bareGeminiConversationId(id: string): string {
  return id.replace(/^c_/, '');
}

/**
 * Attach RPC last-activity times to sidebar-scraped conversations.
 *
 * Keeps the sidebar rows (and their order) and fills each one's `updatedAt`
 * from the RPC listing; conversations only the RPC returned (the sidebar is
 * virtualized and may not have rendered them) are appended with bare ids so
 * they match rows stored by earlier syncs.
 *
 * @param limit - optional cap on the merged list
 */
export function mergeGeminiConversationTimes(
  scraped: readonly ChatSummary[],
  rpcListed: readonly GeminiConversationListItem[],
  limit?: number,
): ChatSummary[] {
  const byId = new Map<string, GeminiConversationListItem>();
  for (const item of rpcListed) byId.set(bareGeminiConversationId(item.id), item);

  const out: ChatSummary[] = [];
  const seen = new Set<string>();
  for (const row of scraped) {
    const bare = bareGeminiConversationId(row.id);
    if (seen.has(bare)) continue;
    seen.add(bare);
    const rpc = byId.get(bare);
    out.push({
      ...row,
      title: row.title || rpc?.title,
      updatedAt: row.updatedAt ?? rpc?.updatedAt,
    });
  }
  for (const item of rpcListed) {
    const bare = bareGeminiConversationId(item.id);
    if (seen.has(bare)) continue;
    seen.add(bare);
    out.push({
      id: bare,
      title: item.title,
      url: `https://gemini.google.com/app/${bare}`,
      updatedAt: item.updatedAt,
    });
  }
  return limit !== undefined && limit >= 0 ? out.slice(0, limit) : out;
}

/**
 * Spread exchange times (oldest first) over extracted chat turns.
 *
 * Each exchange is a user prompt plus the model reply, so the turns must
 * alternate user/assistant and number exactly twice the exchanges; otherwise
 * the mapping is ambiguous and nothing is assigned.
 *
 * @returns per-turn ISO times aligned with `roles`, or `undefined` when the
 *   shapes do not line up
 */
export function assignExchangeTimesToTurns(
  roles: readonly string[],
  exchangeTimesOldestFirst: readonly (Date | undefined)[],
): (string | undefined)[] | undefined {
  if (roles.length === 0 || roles.length !== exchangeTimesOldestFirst.length * 2) {
    return undefined;
  }
  for (let i = 0; i < roles.length; i++) {
    if (roles[i] !== (i % 2 === 0 ? 'user' : 'assistant')) return undefined;
  }
  return roles.map((_, i) => exchangeTimesOldestFirst[Math.floor(i / 2)]?.toISOString());
}

/**
 * Call one `batchexecute` RPC from inside the signed-in Gemini page.
 *
 * @returns the decoded payload, or `undefined` on any failure (no XSRF token,
 *   HTTP error, unexpected body)
 */
export async function callGeminiBatchExecute(
  frame: Frame,
  rpcId: string,
  payload: unknown,
): Promise<unknown> {
  return (await callGeminiBatchExecuteWithStatus(frame, rpcId, payload)).payload;
}

/** The outcome of one `batchexecute` call, for callers that must tell failures apart. */
export interface GeminiBatchExecuteAnswer {
  /** HTTP status; 0 when the request was not sent (no XSRF token) or never completed. */
  status: number;
  /** The decoded payload, when the response held one for the RPC. */
  payload: unknown;
  /** The server answered 2xx but the body held no decodable payload for the RPC. */
  unparseable: boolean;
}

/**
 * {@link callGeminiBatchExecute}, keeping the HTTP status and whether a 2xx
 * body could not be decoded (the chat-history sync reports that as a
 * `parse` failure, `specs/Chat-History-Sync-State.md` §5.5).
 */
export async function callGeminiBatchExecuteWithStatus(
  frame: Frame,
  rpcId: string,
  payload: unknown,
): Promise<GeminiBatchExecuteAnswer> {
  const answer = await frame
    .evaluate(
      async ({ rpcId: id, payloadJson }: { rpcId: string; payloadJson: string }) => {
        // `WIZ_global_data` is the Google app bootstrap config: `SNlM0e` is the
        // XSRF token, `FdrFJe` the session id, `cfb2h` the server build label.
        const wiz = (window as unknown as { WIZ_global_data?: Record<string, string> })
          .WIZ_global_data;
        if (!wiz?.SNlM0e) return { status: 0 };
        const params = new URLSearchParams({
          rpcids: id,
          'source-path': location.pathname || '/app',
          rt: 'c',
          _reqid: String(100000 + Math.floor(Math.random() * 900000)),
        });
        if (wiz.cfb2h) params.set('bl', wiz.cfb2h);
        if (wiz.FdrFJe) params.set('f.sid', wiz.FdrFJe);
        const form = new URLSearchParams({
          'f.req': JSON.stringify([[[id, payloadJson, null, 'generic']]]),
          at: wiz.SNlM0e,
        });
        const resp = await fetch(`/_/BardChatUi/data/batchexecute?${params.toString()}`, {
          method: 'POST',
          credentials: 'include',
          headers: { 'Content-Type': 'application/x-www-form-urlencoded;charset=UTF-8' },
          body: form.toString(),
        });
        return { status: resp.status, text: resp.ok ? await resp.text() : undefined };
      },
      { rpcId, payloadJson: JSON.stringify(payload) },
    )
    .catch((): { status: number; text?: string } => ({ status: 0 }));
  if (typeof answer.text !== 'string') {
    return { status: answer.status, payload: undefined, unparseable: false };
  }
  const decoded = parseBatchExecuteResponse(answer.text, rpcId);
  return { status: answer.status, payload: decoded, unparseable: decoded === undefined };
}

/** The `MaZiqc` listing, and whether the server answered it at all. */
export interface GeminiConversationListing {
  /**
   * The first `MaZiqc` request returned a decoded payload. `false` means the
   * request got no answer (no XSRF token in the page, an HTTP error, an error
   * envelope), which is not the same as an account with no conversations.
   */
  answered: boolean;
  /** Conversations in the sidebar's order (newest first). */
  items: GeminiConversationListItem[];
  /**
   * The listing was followed to its end: a page without a next token, or a
   * page that added nothing new. False when a request failed part-way, the
   * page bound was hit, or `maxItems` cut the list
   * (`specs/Chat-History-Sync-State.md` §5.4).
   */
  complete: boolean;
}

/**
 * List the account's Gemini conversations with their last-activity times,
 * telling a listing that answered "no conversations" apart from one that got
 * no answer.
 *
 * A decoded payload is an answer even when it has no rows; `callGeminiBatchExecute`
 * yields `undefined` for every failure, including the error envelope
 * (`["wrb.fr", id, null, …]`) the server sends instead of a payload.
 */
export async function listGeminiConversationsWithStatus(
  frame: Frame,
  maxItems: number,
): Promise<GeminiConversationListing> {
  const out: GeminiConversationListItem[] = [];
  const seen = new Set<string>();
  let answered = false;
  let complete = false;
  let token: string | undefined;
  for (let page = 0; page < MAX_PAGES && out.length < maxItems; page++) {
    const payload = await callGeminiBatchExecute(frame, 'MaZiqc', [
      LIST_PAGE_SIZE,
      token ?? null,
      LIST_FILTER,
    ]);
    if (!Array.isArray(payload)) break;
    answered = true;
    const parsed = parseGeminiConversationList(payload);
    const before = out.length;
    for (const item of parsed.items) {
      if (seen.has(item.id)) continue;
      seen.add(item.id);
      out.push(item);
    }
    // Stop on the last page, and on a page that adds nothing new (a token the
    // server keeps re-issuing would otherwise spin until MAX_PAGES).
    if (!parsed.nextPageToken || out.length === before) {
      complete = true;
      break;
    }
    if (parsed.nextPageToken === token) break;
    token = parsed.nextPageToken;
  }
  return {
    answered,
    items: out.slice(0, maxItems),
    complete: complete && out.length <= maxItems,
  };
}

/**
 * List the account's Gemini conversations with their last-activity times.
 *
 * @returns conversations in the sidebar's order (newest first); empty when the
 *   RPC is unavailable (see {@link listGeminiConversationsWithStatus} to tell
 *   the two apart)
 */
export async function listGeminiConversations(
  frame: Frame,
  maxItems: number,
): Promise<GeminiConversationListItem[]> {
  return (await listGeminiConversationsWithStatus(frame, maxItems)).items;
}

/**
 * Read a conversation through `hNvQHb`, following page tokens.
 *
 * @param conversationId - `c_…` or bare id
 * @returns the decoded payload of every page, in fetch order (each page
 *   lists exchanges newest first); empty when the RPC is unavailable
 */
export async function fetchGeminiConversationPages(
  frame: Frame,
  conversationId: string,
): Promise<unknown[]> {
  return (await fetchGeminiConversationPagesWithStatus(frame, conversationId)).pages;
}

/** A `hNvQHb` read, with how its first request ended. */
export interface GeminiConversationRead {
  /** The decoded payload of every page with exchanges, in fetch order. */
  pages: unknown[];
  /** The first request returned a decoded payload (possibly with no exchanges). */
  answered: boolean;
  /** HTTP status of the first request (0 when it was not sent or never completed). */
  status: number;
  /** The first request answered 2xx with a body that held no decodable payload. */
  unparseable: boolean;
}

/**
 * {@link fetchGeminiConversationPages}, telling an answered read with no
 * exchanges (an empty conversation) apart from one that got no answer or an
 * undecodable body (`specs/Chat-History-Sync-State.md` §5.5).
 */
export async function fetchGeminiConversationPagesWithStatus(
  frame: Frame,
  conversationId: string,
): Promise<GeminiConversationRead> {
  const cid = conversationId.startsWith('c_') ? conversationId : `c_${conversationId}`;
  const pages: unknown[] = [];
  const read: GeminiConversationRead = { pages, answered: false, status: 0, unparseable: false };
  let token: string | undefined;
  for (let page = 0; page < MAX_PAGES; page++) {
    const answer = await callGeminiBatchExecuteWithStatus(frame, 'hNvQHb', [
      cid,
      READ_PAGE_SIZE,
      token ?? null,
      1,
      [0],
      [4],
      null,
      1,
    ]);
    const payload = answer.payload;
    if (page === 0) {
      read.status = answer.status;
      read.unparseable = answer.unparseable;
      read.answered = Array.isArray(payload);
    }
    const parsed = parseGeminiConversationExchangeTimes(payload);
    if (parsed.items.length === 0) break;
    pages.push(payload);
    if (!parsed.nextPageToken || parsed.nextPageToken === token) break;
    token = parsed.nextPageToken;
  }
  return read;
}

/** Exchange times of already-fetched `hNvQHb` pages, oldest first. */
export function exchangeTimesFromPages(pages: readonly unknown[]): (Date | undefined)[] {
  return pages.flatMap(page => parseGeminiConversationExchangeTimes(page).items).reverse();
}

/**
 * Read a conversation's exchange times, oldest first.
 *
 * @param conversationId - `c_…` or bare id
 * @returns one entry per exchange (`undefined` where an exchange carries no
 *   time); empty when the RPC is unavailable
 */
export async function fetchGeminiExchangeTimes(
  frame: Frame,
  conversationId: string,
): Promise<(Date | undefined)[]> {
  return exchangeTimesFromPages(await fetchGeminiConversationPages(frame, conversationId));
}
