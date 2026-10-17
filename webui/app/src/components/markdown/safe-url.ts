/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * URL classification for untrusted Markdown (chat transcripts, LLM output).
 *
 * Only three kinds of link destination are ever rendered as a live link:
 * absolute `http(s):` URLs and `mailto:` addresses (opened externally), and
 * same-document `#fragment` references (footnotes). Everything else —
 * `javascript:`, `data:`, `vbscript:`, `file:`, relative paths that would
 * navigate the app itself — is treated as unsafe and rendered as plain text.
 */

/** The result of classifying a link destination. */
export type SafeHref =
  | { kind: 'external'; href: string; domain: string }
  | { kind: 'mailto'; href: string; domain: string }
  | { kind: 'fragment'; href: string };

/**
 * Classify an untrusted link destination. Returns `null` when the URL must not
 * be rendered as a link.
 *
 * Parsing goes through the WHATWG `URL` parser so that obfuscations such as
 * `java\tscript:` or leading control characters are normalised exactly as a
 * browser would normalise them before the protocol is checked.
 */
export function classifyHref(raw: string | null | undefined): SafeHref | null {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (trimmed.length === 0) return null;

  if (trimmed.startsWith('#')) {
    // Same-document reference. Restrict to a conservative id charset so the
    // fragment can be passed to `querySelector` safely after CSS escaping.
    return /^#[\w:.-]{1,200}$/.test(trimmed) ? { kind: 'fragment', href: trimmed } : null;
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    // Relative or malformed URL: it would resolve against the app origin and
    // navigate the app window, so it is never linkified.
    return null;
  }

  if (parsed.protocol === 'http:' || parsed.protocol === 'https:') {
    if (!parsed.hostname) return null;
    return { kind: 'external', href: parsed.href, domain: displayDomain(parsed.hostname) };
  }
  if (parsed.protocol === 'mailto:') {
    const at = parsed.pathname.lastIndexOf('@');
    return {
      kind: 'mailto',
      href: parsed.href,
      domain: at >= 0 ? parsed.pathname.slice(at + 1) : parsed.pathname,
    };
  }
  return null;
}

/**
 * Return the absolute `http(s)` form of `raw`, or `null`. Used for resources
 * the user explicitly opts into loading (images).
 */
export function safeHttpUrl(raw: string | null | undefined): string | null {
  const classified = classifyHref(raw);
  return classified?.kind === 'external' ? classified.href : null;
}

/** Hostname shown to the user: lowercase, without a leading `www.`. */
export function displayDomain(hostname: string): string {
  return hostname.toLowerCase().replace(/^www\./, '');
}

/** Escape text for inclusion in HTML element content or a quoted attribute. */
export function escapeHtml(text: string): string {
  return text
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}
