/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * What the detail's Copy menu copies (specs/LLM-Traffic-Visualizer.md
 * LTV-AREQ4): the call as cURL with its (already redacted) headers, the
 * request and response bodies, the exchange id, a link to it. The headers
 * the proxy redacted stay redacted; a credential header is written as a
 * placeholder whatever its stored value.
 */

import type { LlmTrafficExchangeDetail } from '@agent-harbor/rest-client';

export type CopyKind = 'curl' | 'request' | 'response' | 'id' | 'link';

const SENSITIVE = /^(authorization|x-api-key|api-key|cookie|proxy-authorization|x-goog-api-key)$/i;

const shellQuote = (text: string) => `'${text.replace(/'/g, `'\\''`)}'`;

function pretty(text: string): string {
  try {
    return JSON.stringify(JSON.parse(text), null, 2);
  } catch {
    return text;
  }
}

/** The call as a cURL command line. */
export function curlOf(detail: LlmTrafficExchangeDetail): string {
  const s = detail.summary;
  const scheme = s.transport === 'websocket' ? 'wss' : 'https';
  const lines = [
    `curl -X ${s.method || 'POST'} ${shellQuote(`${scheme}://${s.host || 'unknown'}${s.path}`)}`,
  ];
  for (const [name, value] of detail.request?.headers ?? []) {
    const shown = SENSITIVE.test(name) ? `<${name.toLowerCase()}>` : value;
    lines.push(`  -H ${shellQuote(`${name}: ${shown}`)}`);
  }
  if (detail.request?.body) lines.push(`  --data-raw ${shellQuote(detail.request.body)}`);
  return lines.join(' \\\n');
}

export function copyText(kind: CopyKind, detail: LlmTrafficExchangeDetail, link: string): string {
  switch (kind) {
    case 'curl':
      return curlOf(detail);
    case 'request':
      return pretty(detail.request?.body ?? '');
    case 'response':
      return pretty(detail.response?.body ?? '');
    case 'id':
      return detail.summary.id;
    case 'link':
      return link;
  }
}
