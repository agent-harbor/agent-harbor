/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * Per-site modes of an Agent Browser Profile (BRW-AREQ3 in
 * specs/Browser-Automation/Browser-Command.md), as enforced by the Electron
 * automation host.
 *
 * The operator writes the modes in the profile's `metadata.json`
 * (`siteModes`, specs/Agent-Browsers/Agent-Browser-Profiles.md § Site modes).
 * The Rust side (`crates/agent-browser-profiles/src/site_modes.rs`) parses
 * and normalizes that block and `ah browser` sends the normalized form here
 * with `sessionOpen`; this module re-validates it (the host never trusts that
 * its caller normalized correctly) and decides, per request, whether an agent
 * may send it.
 *
 * - `agent`: everything is allowed.
 * - `read-only`: only requests with a safe method (RFC 9110 §9.2.1:
 *   https://www.rfc-editor.org/rfc/rfc9110#section-9.2.1) are allowed. A
 *   search form submitted with GET is a read and is allowed; a POST form,
 *   a POST fetch, a beacon, PUT/PATCH/DELETE are refused.
 * - `operator-only`: no request at all.
 *
 * Matching (the same rules as the Rust matcher, kept identical by the shared
 * vectors in tests/fixtures/browser-site-modes/vectors.json): the request's
 * host is taken from the WHATWG URL parser (lowercase, punycode, IPv6 in
 * brackets; https://url.spec.whatwg.org/#host-parsing) with one trailing dot
 * removed. A domain rule covers the domain and its subdomains on label
 * boundaries, the longest covering rule wins; an IP rule covers exactly that
 * address; anything else gets the policy's default.
 *
 * Two host spellings would otherwise slip past the rules, so they are
 * handled here rather than left to the network stack:
 *
 * - An IPv4-mapped IPv6 address (`[::ffff:127.0.0.1]`, which the URL parser
 *   serializes as `[::ffff:7f00:1]`) reaches the IPv4 host on a dual-stack
 *   machine, so it is matched as that IPv4 address
 *   (https://www.rfc-editor.org/rfc/rfc4291#section-2.5.5.2).
 * - A network URL whose host has an empty label (`.shop.example`,
 *   `shop..example`, `shop.example..`) cannot be matched against the rules,
 *   yet Chromium may still resolve it (every `*.localhost` name is loopback
 *   to it, and a resolver or proxy may drop the stray dots). Such a request
 *   gets the policy's most restrictive mode: the matcher fails closed.
 */

export type SiteMode = 'agent' | 'read-only' | 'operator-only';

export const SITE_MODES: readonly SiteMode[] = ['agent', 'read-only', 'operator-only'];

/** One normalized rule. `site` is an ASCII lowercase domain or an IP address. */
export interface SiteModeRule {
  site: string;
  mode: SiteMode;
}

/** The normalized policy `ah browser` sends with `sessionOpen`. */
export interface SitePolicy {
  default: SiteMode;
  sites: SiteModeRule[];
}

/** The mode in force for a host and the rule that set it (`null`: the default). */
export interface SiteModeMatch {
  mode: SiteMode;
  site: string | null;
  /** The host could not be matched; `mode` is the policy's most restrictive one. */
  unmatchableHost?: true;
}

/** Why a request was refused; carried on the agent-facing error. */
export interface SiteModeRefusal {
  url: string;
  method: string;
  mode: SiteMode;
  /** The rule that matched, or `null` when the policy's default applied. */
  site: string | null;
  host: string;
  /**
   * Set when the URL's host could not be matched against the rules (an empty
   * label) and the policy's most restrictive mode applied instead.
   */
  unmatchableHost?: true;
}

/** Methods RFC 9110 §9.2.1 defines as safe. */
const SAFE_METHODS = new Set(['GET', 'HEAD', 'OPTIONS', 'TRACE']);

/** Thrown by {@link parseSitePolicy} for a malformed policy. */
export class SitePolicyError extends Error {
  constructor(message: string) {
    super(message);
    this.name = 'SitePolicyError';
  }
}

function isSiteMode(value: unknown): value is SiteMode {
  return typeof value === 'string' && (SITE_MODES as readonly string[]).includes(value);
}

/** The schemes whose URLs are fetched from a network host. */
const NETWORK_SCHEMES = ['http:', 'https:', 'ws:', 'wss:'];

/**
 * The URL's host as the URL parser gives it, or `null` when the URL does not
 * parse or has no network host: blob: URLs carry an origin but never reach
 * the network; about:, data: and file: have no network host.
 */
function networkHostname(url: string): string | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  return NETWORK_SCHEMES.includes(parsed.protocol) ? parsed.hostname : null;
}

/** `[::ffff:7f00:1]` as `127.0.0.1`; any other host unchanged. */
function unmapIpv4MappedIpv6(host: string): string {
  // The URL parser always serializes the mapped form with the last 32 bits
  // as two hex groups (https://url.spec.whatwg.org/#concept-ipv6-serializer).
  const mapped = /^\[::ffff:([0-9a-f]{1,4}):([0-9a-f]{1,4})\]$/.exec(host);
  if (mapped === null) return host;
  const [high, low] = [parseInt(mapped[1], 16), parseInt(mapped[2], 16)];
  return [high >> 8, high & 0xff, low >> 8, low & 0xff].join('.');
}

/**
 * The normalized host of a URL, or `null` for a URL without a network host
 * (`about:blank`, `data:`, `blob:`, `file:`), one that does not parse, or a
 * network URL whose host has an empty label (see the module comment: the
 * matcher treats that last case as unmatchable, not as host-less).
 */
export function normalizedUrlHost(url: string): string | null {
  const hostname = networkHostname(url);
  if (hostname === null) return null;
  const host = unmapIpv4MappedIpv6(hostname.endsWith('.') ? hostname.slice(0, -1) : hostname);
  if (host === '' || (!host.startsWith('[') && host.split('.').some(label => label === ''))) {
    return null;
  }
  return host;
}

/** Whether `site` is already in the normalized form a rule must have. */
function isNormalizedSite(site: string): boolean {
  const reparsed = normalizedUrlHost(`http://${site}/`);
  return reparsed === site && !site.includes('*');
}

function isIpHost(host: string): boolean {
  return host.startsWith('[') || /^\d{1,3}(\.\d{1,3}){3}$/.test(host);
}

/**
 * Validate the normalized policy sent over RPC. Throws {@link SitePolicyError}.
 * Accepts only the normalized form (no Unicode, upper case, trailing dots,
 * ports or URLs); the Rust parser is where operator spellings are accepted.
 */
export function parseSitePolicy(raw: unknown): SitePolicy {
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new SitePolicyError('siteModes must be an object');
  }
  const obj = raw as Record<string, unknown>;
  if (!isSiteMode(obj.default)) {
    throw new SitePolicyError(`siteModes.default must be one of: ${SITE_MODES.join(', ')}`);
  }
  if (!Array.isArray(obj.sites)) {
    throw new SitePolicyError('siteModes.sites must be an array');
  }
  const seen = new Set<string>();
  const sites = obj.sites.map((entry: unknown, idx: number): SiteModeRule => {
    if (typeof entry !== 'object' || entry === null) {
      throw new SitePolicyError(`siteModes.sites[${idx}] must be an object`);
    }
    const { site, mode } = entry as Record<string, unknown>;
    if (typeof site !== 'string' || !isNormalizedSite(site)) {
      throw new SitePolicyError(
        `siteModes.sites[${idx}].site must be a normalized host (got ${JSON.stringify(site)})`,
      );
    }
    if (!isSiteMode(mode)) {
      throw new SitePolicyError(
        `siteModes.sites[${idx}].mode must be one of: ${SITE_MODES.join(', ')}`,
      );
    }
    if (seen.has(site)) {
      throw new SitePolicyError(`siteModes.sites[${idx}].site '${site}' is a duplicate`);
    }
    seen.add(site);
    return { site, mode };
  });
  return { default: obj.default, sites };
}

/** Whether the policy restricts nothing. */
export function isUnrestrictedSitePolicy(policy: SitePolicy): boolean {
  return policy.default === 'agent' && policy.sites.every(rule => rule.mode === 'agent');
}

/** Modes from least to most restrictive. */
const MODE_ORDER: readonly SiteMode[] = ['agent', 'read-only', 'operator-only'];

/** The most restrictive mode the policy gives any host. */
function strictestMode(policy: SitePolicy): SiteMode {
  return [policy.default, ...policy.sites.map(rule => rule.mode)].reduce((a, b) =>
    MODE_ORDER.indexOf(b) > MODE_ORDER.indexOf(a) ? b : a,
  );
}

function ruleCovers(rule: string, host: string): boolean {
  if (rule === host) return true;
  if (isIpHost(rule) || isIpHost(host)) return false;
  return host.length > rule.length && host.endsWith(`.${rule}`);
}

/** The mode for a URL, or `null` when the URL has no network host. */
export function siteModeForUrl(policy: SitePolicy, url: string): SiteModeMatch | null {
  const host = normalizedUrlHost(url);
  if (host === null) {
    if (networkHostname(url) === null) return null;
    // A network host the rules cannot be matched against: fail closed.
    return { mode: strictestMode(policy), site: null, unmatchableHost: true };
  }
  let best: SiteModeRule | null = null;
  for (const rule of policy.sites) {
    if (ruleCovers(rule.site, host) && (best === null || rule.site.length > best.site.length)) {
      best = rule;
    }
  }
  return best === null
    ? { mode: policy.default, site: null }
    : { mode: best.mode, site: best.site };
}

/** Whether `mode` lets an agent send a request with `method`. */
export function siteModePermitsMethod(mode: SiteMode, method: string): boolean {
  if (mode === 'agent') return true;
  if (mode === 'operator-only') return false;
  return SAFE_METHODS.has(method.toUpperCase());
}

/**
 * The refusal for a request, or `null` when the policy allows it. A missing
 * policy allows everything (the profile names no modes).
 */
export function siteModeRefusal(
  policy: SitePolicy | undefined,
  url: string,
  method: string,
): SiteModeRefusal | null {
  if (policy === undefined) return null;
  const matched = siteModeForUrl(policy, url);
  if (matched === null || siteModePermitsMethod(matched.mode, method)) return null;
  return {
    url,
    method: method.toUpperCase(),
    mode: matched.mode,
    site: matched.site,
    host: normalizedUrlHost(url) ?? networkHostname(url) ?? '',
    ...(matched.unmatchableHost === true ? { unmatchableHost: true as const } : {}),
  };
}

/** The agent-facing message for a refusal. */
export function describeSiteModeRefusal(refusal: SiteModeRefusal): string {
  const scope =
    refusal.unmatchableHost === true
      ? `host ${refusal.host} cannot be matched against this profile's site modes, so the most restrictive one (${refusal.mode}) applies`
      : refusal.site === null
        ? `the profile's default site mode is ${refusal.mode}`
        : `site ${refusal.site} is ${refusal.mode} in this profile`;
  const what =
    refusal.mode === 'operator-only'
      ? 'agents may not load it'
      : `agents may only read it (GET, HEAD), not send ${refusal.method}`;
  return `refused ${refusal.method} ${refusal.url}: ${scope}; ${what}`;
}
