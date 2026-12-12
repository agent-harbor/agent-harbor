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
 *   a POST fetch, a beacon, PUT/PATCH/DELETE are refused. A WebSocket
 *   (`ws:`/`wss:`) is refused too: its opening handshake is a GET
 *   (RFC 6455 §4.1: https://www.rfc-editor.org/rfc/rfc6455#section-4.1),
 *   but every message sent over the socket afterwards can change state, and
 *   no method says which.
 * - `operator-only`: no request at all.
 *
 * Where the policy comes from: the host reads it itself from the profile's
 * `metadata.json` ({@link loadProfileSitePolicy}) every time it opens an
 * agent-driven session for a profile, so no caller can open a profile's
 * pages without its modes (specs/Browser-Automation/Browser-Command.md
 * § Site modes, "Which paths are bound"). {@link parseSiteModesConfig}
 * accepts the operator's spellings, exactly as the Rust parser does;
 * {@link parseSitePolicy} accepts only the normalized form `ah browser`
 * also sends with `sessionOpen`.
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

import { readFileSync, realpathSync } from 'fs';
import { isIPv6 } from 'net';
import { basename, dirname, join, resolve } from 'path';

export type SiteMode = 'agent' | 'read-only' | 'operator-only';

export const SITE_MODES: readonly SiteMode[] = ['agent', 'read-only', 'operator-only'];

/** One normalized rule. `site` is an ASCII lowercase domain or an IP address. */
export interface SiteModeRule {
  site: string;
  mode: SiteMode;
  /**
   * Who wrote the rule and why, when it was not the operator by hand:
   * `site-pack:<extension>/<pack>` for a rule enabling a bundled site pack
   * wrote (SITE-AREQ4's stated reason). It never changes what the rule
   * matches or which requests its mode allows; it does keep the rule from
   * reaching this machine's or its network's local addresses
   * ({@link siteModesAdmitLocalHost}). Port of `SiteRule::source` in Rust.
   */
  source?: string;
}

/** The longest `source` a rule may carry (`MAX_RULE_SOURCE_LEN` in Rust). */
export const MAX_RULE_SOURCE_LEN = 200;

/**
 * A rule's raw `source`: absent, or a string of 1 to
 * {@link MAX_RULE_SOURCE_LEN} characters with no control character. Throws
 * {@link SitePolicyError}.
 */
function parseRuleSource(value: unknown, label: string): string | undefined {
  if (value === undefined) return undefined;
  if (typeof value !== 'string') {
    throw new SitePolicyError(`${label}.source must be a string`);
  }
  const length = Array.from(value).length;
  // Unicode general category Cc, as Rust's `char::is_control`.
  if (length === 0 || length > MAX_RULE_SOURCE_LEN || /\p{Cc}/u.test(value)) {
    throw new SitePolicyError(
      `${label}.source must be 1 to ${MAX_RULE_SOURCE_LEN} characters with no control character`,
    );
  }
  return value;
}

/** `{ site, mode }` with `source` only when the rule has one. */
function makeRule(site: string, mode: SiteMode, source: string | undefined): SiteModeRule {
  return source === undefined ? { site, mode } : { site, mode, source };
}

/** The normalized policy `ah browser` sends with `sessionOpen`. */
export interface SitePolicy {
  default: SiteMode;
  sites: SiteModeRule[];
  /**
   * Set only on the policy a site pack's run follows ({@link sitePackPolicy}):
   * the pack whose declared domains are its `sites`. A request the rules do
   * not cover is outside those domains, and its refusal says so.
   */
  pack?: { name: string; domains: string[] };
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
  /**
   * `outside-pack-domains` when a site pack's run was refused a host its
   * pack does not declare (SITE-AREQ3, {@link sitePackPolicy}).
   */
  reason?: 'outside-pack-domains';
  /** The site pack whose run was refused, with `reason`. */
  pack?: string;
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
  return hostname === null ? null : normalizeParsedHostname(hostname);
}

/**
 * A hostname the URL parser produced, normalized as a rule or request host:
 * one trailing dot removed, an IPv4-mapped IPv6 address as IPv4; `null` when
 * a label is empty.
 */
function normalizeParsedHostname(hostname: string): string | null {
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
    const { site, mode, source } = entry as Record<string, unknown>;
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
    const ruleSource = parseRuleSource(source, `siteModes.sites[${idx}]`);
    if (seen.has(site)) {
      throw new SitePolicyError(`siteModes.sites[${idx}].site '${site}' is a duplicate`);
    }
    seen.add(site);
    return makeRule(site, mode, ruleSource);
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

/**
 * The explicit `sites` entry that covers the host of `url` (the most
 * specific one), or `null` when none does: the policy's `default` is not an
 * entry, and a URL without a matchable network host has none. Covering is
 * not enough to reach local addresses ({@link siteModesAdmitLocalHost}).
 */
export function explicitSiteRuleFor(policy: SitePolicy, url: string): SiteModeRule | null {
  const host = normalizedUrlHost(url);
  if (host === null) return null;
  let best: SiteModeRule | null = null;
  for (const rule of policy.sites) {
    if (ruleCovers(rule.site, host) && (best === null || rule.site.length > best.site.length)) {
      best = rule;
    }
  }
  return best;
}

/**
 * Whether a browser the daemon hosts for an agent session may reach this
 * machine's or its network's local addresses (loopback, private, link-local,
 * this host's own interfaces) for `host`, by the profile's site modes
 * (specs/Browser-Automation/Browser-Command.md § "From inside a sandbox";
 * `egress-proxy.ts`). `host` is the destination as the egress proxy has it:
 * a hostname, an IPv4 literal or an IPv6 literal with or without brackets.
 *
 * A mode is a permission to act on a site, not to reach this host's
 * networks, so only an entry that is the operator's own statement that the
 * profile is meant for exactly this host admits it:
 *
 * - its `site` is the host itself, normalized as the matcher normalizes a
 *   request's host ({@link normalizedUrlHost}). A domain entry still gives
 *   its subdomains its mode ({@link siteModeForUrl}), never this exception:
 *   otherwise allowing a public site would let any of its subdomains whose
 *   first DNS answer is an internal address reach that address;
 * - it carries no `source`: an entry a site pack wrote when its Extension
 *   was enabled names the pack's public domains, not the operator's
 *   intranet;
 * - its mode is `agent` or `read-only`; the policy's `default` is no entry.
 *
 * `undefined` (no site modes) and a host that cannot be matched admit
 * nothing.
 */
export function siteModesAdmitLocalHost(policy: SitePolicy | undefined, host: string): boolean {
  if (policy === undefined) return false;
  // The proxy hands over a parsed host; anything that could make the URL
  // below name another host than `host` is refused rather than reparsed.
  if (host === '' || /[\s/\\@?#]/.test(host)) return false;
  const authority = host.includes(':') && !host.startsWith('[') ? `[${host}]` : host;
  const normalized = normalizedUrlHost(`http://${authority}/`);
  if (normalized === null) return false;
  const rule = policy.sites.find(entry => entry.site === normalized);
  return rule !== undefined && rule.source === undefined && rule.mode !== 'operator-only';
}

/** Whether `mode` lets an agent send a request with `method`. */
export function siteModePermitsMethod(mode: SiteMode, method: string): boolean {
  if (mode === 'agent') return true;
  if (mode === 'operator-only') return false;
  return SAFE_METHODS.has(method.toUpperCase());
}

/** Whether `url` opens a WebSocket (`ws:` or `wss:`). */
export function isWebSocketUrl(url: string): boolean {
  return /^wss?:/i.test(url);
}

/**
 * Whether `mode` lets an agent send `method` to `url`. Unlike
 * {@link siteModePermitsMethod} this knows that a WebSocket can write over
 * a GET handshake, so `read-only` refuses it (module documentation).
 */
export function siteModePermitsRequest(mode: SiteMode, method: string, url: string): boolean {
  if (mode === 'read-only' && isWebSocketUrl(url)) return false;
  return siteModePermitsMethod(mode, method);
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
  if (matched === null || siteModePermitsRequest(matched.mode, method, url)) return null;
  return {
    url,
    method: method.toUpperCase(),
    mode: matched.mode,
    site: matched.site,
    host: normalizedUrlHost(url) ?? networkHostname(url) ?? '',
    ...(matched.unmatchableHost === true ? { unmatchableHost: true as const } : {}),
    // In a pack's policy every declared domain has a rule, so a request no
    // rule covers is outside the pack's domains.
    ...(policy.pack !== undefined && matched.site === null
      ? { reason: 'outside-pack-domains' as const, pack: policy.pack.name }
      : {}),
  };
}

/** The agent-facing message for a refusal. */
export function describeSiteModeRefusal(refusal: SiteModeRefusal): string {
  if (refusal.reason === 'outside-pack-domains') {
    return `refused ${refusal.method} ${refusal.url}: host ${refusal.host} is outside the domains site pack ${refusal.pack ?? ''} declares; a pack's scripts may reach only its declared domains`;
  }
  const scope =
    refusal.unmatchableHost === true
      ? `host ${refusal.host} cannot be matched against this profile's site modes, so the most restrictive one (${refusal.mode}) applies`
      : refusal.site === null
        ? `the profile's default site mode is ${refusal.mode}`
        : `site ${refusal.site} is ${refusal.mode} in this profile`;
  const what =
    refusal.mode === 'operator-only'
      ? 'agents may not load it'
      : isWebSocketUrl(refusal.url)
        ? 'agents may only read it, and a WebSocket can write'
        : `agents may only read it (GET, HEAD), not send ${refusal.method}`;
  return `refused ${refusal.method} ${refusal.url}: ${scope}; ${what}`;
}

/** Two normalized policies are the same (same default, same rules in order). */
export function sitePoliciesEqual(a: SitePolicy, b: SitePolicy): boolean {
  return (
    a.default === b.default &&
    a.sites.length === b.sites.length &&
    a.sites.every(
      (entry, idx) =>
        entry.site === b.sites[idx].site &&
        entry.mode === b.sites[idx].mode &&
        entry.source === b.sites[idx].source,
    )
  );
}

/**
 * The policy a page follows while the person signs it in during
 * `ah browser real-sites sign-in` (specs/Browser-Automation/Browser-Command.md
 * § The real-site suite, Consoles): `policy` with the one explicit rule for
 * `site` turned from `read-only` to `agent`, so the sign-in form the person
 * submits through the remote view may post. Nothing else changes: other
 * sites, subdomains with rules of their own and the default keep their
 * modes.
 *
 * Only a `read-only` rule is widened. A site without an explicit rule (the
 * default would govern it), an `operator-only` site (the agent may not even
 * load it) and an `agent` site (nothing to widen) are refused, as is a
 * missing policy, so a caller cannot use the override to widen anything the
 * operator did not name read-only. Throws {@link SitePolicyError}.
 */
export function personSignInSitePolicy(policy: SitePolicy | undefined, site: unknown): SitePolicy {
  if (policy === undefined) {
    throw new SitePolicyError('personSignIn: the profile restricts no site');
  }
  if (typeof site !== 'string' || !isNormalizedSite(site)) {
    throw new SitePolicyError(
      `personSignIn.site must be a normalized host (got ${JSON.stringify(site)})`,
    );
  }
  const rule = policy.sites.find(candidate => candidate.site === site);
  if (rule === undefined || rule.mode !== 'read-only') {
    throw new SitePolicyError(
      `personSignIn.site '${site}' is not a read-only site of this profile's site modes`,
    );
  }
  return {
    default: policy.default,
    sites: policy.sites.map(candidate =>
      candidate === rule ? { site: candidate.site, mode: 'agent' } : { ...candidate },
    ),
  };
}

/**
 * Parse `options.personSignIn` of a `sessionEvalScript` call: `undefined`,
 * or an object with only a string `site`, on a run whose caller answers
 * `requestHumanAttention` (`hostRequests`): the widening exists only while
 * a handoff of the run waits on the person. The site itself is checked
 * against the instance's policy when the run starts
 * ({@link personSignInSitePolicy}). Throws {@link SitePolicyError}.
 */
export function parsePersonSignInOption(
  raw: unknown,
  hostRequests: readonly string[],
): { site: string } | undefined {
  if (raw === undefined) return undefined;
  if (
    typeof raw !== 'object' ||
    raw === null ||
    Array.isArray(raw) ||
    typeof (raw as Record<string, unknown>).site !== 'string' ||
    Object.keys(raw).some(key => key !== 'site')
  ) {
    throw new SitePolicyError('personSignIn must be an object with only a string site');
  }
  if (!hostRequests.includes('requestHumanAttention')) {
    throw new SitePolicyError('personSignIn needs a caller that answers requestHumanAttention');
  }
  return { site: (raw as { site: string }).site };
}

// ============================================================================
// Site packs (specs/Extensions.md § "Site packs", SITE-AREQ3)
// ============================================================================

/** The most domains a site pack may declare (`MAX_SITE_PACK_DOMAINS` in Rust). */
export const MAX_SITE_PACK_DOMAINS = 64;

/**
 * `options.sitePack` of a `sessionEvalScript` call: the run is a site pack's
 * script, confined to the pack's declared domains. `ah browser run-script
 * --pack` sends it after the pack passed the trust gate.
 */
export interface SitePackScope {
  /** `<extension>/<pack>`. */
  name: string;
  /** The declared domains, normalized. */
  domains: string[];
  /** The site's default mode the pack declares (SITE-AREQ4). */
  defaultMode: SiteMode;
}

/**
 * Parse `options.sitePack`: `undefined`, or an object with exactly `name`
 * (a non-empty string), `domains` (1 to {@link MAX_SITE_PACK_DOMAINS}
 * distinct normalized hosts) and `defaultMode`. A pack's run is never a
 * sign-in run (`personSignIn`). Throws {@link SitePolicyError}.
 */
export function parseSitePackOption(
  raw: unknown,
  personSignIn: boolean,
): SitePackScope | undefined {
  if (raw === undefined) return undefined;
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new SitePolicyError('sitePack must be an object');
  }
  const obj = raw as Record<string, unknown>;
  const unknown = Object.keys(obj).filter(key => !['name', 'domains', 'defaultMode'].includes(key));
  if (unknown.length > 0) {
    throw new SitePolicyError(`sitePack has unknown keys: ${unknown.join(', ')}`);
  }
  if (personSignIn) {
    throw new SitePolicyError('sitePack cannot be combined with personSignIn');
  }
  if (typeof obj.name !== 'string' || obj.name.trim() === '' || obj.name.length > 200) {
    throw new SitePolicyError('sitePack.name must be a non-empty string');
  }
  if (
    !Array.isArray(obj.domains) ||
    obj.domains.length === 0 ||
    obj.domains.length > MAX_SITE_PACK_DOMAINS
  ) {
    throw new SitePolicyError(
      `sitePack.domains must be an array of 1 to ${MAX_SITE_PACK_DOMAINS} hosts`,
    );
  }
  const domains: string[] = [];
  obj.domains.forEach((domain: unknown, idx: number) => {
    if (typeof domain !== 'string' || !isNormalizedSite(domain)) {
      throw new SitePolicyError(
        `sitePack.domains[${idx}] must be a normalized host (got ${JSON.stringify(domain)})`,
      );
    }
    if (domains.includes(domain)) {
      throw new SitePolicyError(`sitePack.domains[${idx}] '${domain}' is a duplicate`);
    }
    domains.push(domain);
  });
  if (!isSiteMode(obj.defaultMode)) {
    throw new SitePolicyError(`sitePack.defaultMode must be one of: ${SITE_MODES.join(', ')}`);
  }
  return { name: obj.name, domains, defaultMode: obj.defaultMode };
}

function stricterMode(a: SiteMode, b: SiteMode): SiteMode {
  return MODE_ORDER.indexOf(b) > MODE_ORDER.indexOf(a) ? b : a;
}

/**
 * The policy a site pack's run follows: the profile's site modes confined to
 * the pack's declared domains (SITE-AREQ3), with the pack's default mode as
 * the starting point for a domain the operator did not name (SITE-AREQ4).
 *
 * - Every host outside the pack's domains is `operator-only` (the policy's
 *   default), so no request of the run reaches it, by any path the profile's
 *   modes are enforced on (the network layer, the navigation gate, the
 *   `goto`/`fetch` pre-checks).
 * - A declared domain covered by an explicit rule of the profile keeps the
 *   operator's mode for it; otherwise it gets the stricter of the profile's
 *   default and the pack's default mode.
 * - An explicit rule of the profile for a host inside a declared domain
 *   (a subdomain) keeps its mode.
 *
 * The pack never loosens what the operator configured: an operator's
 * `operator-only` or `read-only` rule holds inside the pack's domains too.
 */
export function sitePackPolicy(profile: SitePolicy | undefined, scope: SitePackScope): SitePolicy {
  const base: SitePolicy = profile ?? { default: 'agent', sites: [] };
  const sites: SiteModeRule[] = [];
  for (const domain of scope.domains) {
    const explicit = explicitSiteRuleFor(base, `http://${domain}/`);
    const mode = explicit !== null ? explicit.mode : stricterMode(base.default, scope.defaultMode);
    sites.push({ site: domain, mode });
  }
  for (const rule of base.sites) {
    const inside = scope.domains.some(
      domain => rule.site !== domain && ruleCovers(domain, rule.site),
    );
    if (inside && !sites.some(existing => existing.site === rule.site)) {
      sites.push({ ...rule });
    }
  }
  return {
    default: 'operator-only',
    sites,
    pack: { name: scope.name, domains: [...scope.domains] },
  };
}

/**
 * The longest any `sessionEvalScript` run may last (`options.timeoutMs`):
 * five minutes. Every agent script is held to it.
 */
export const MAX_SCRIPT_TIMEOUT_MS = 300_000;

/**
 * The longest a sign-in run (`options.personSignIn`) may last: an hour, so a
 * person who works asynchronously can arrive well after the request is
 * raised (specs/Browser-Automation/Browser-Command.md § The real-site suite,
 * Consoles). Only a run that carries `personSignIn` gets it, and that option
 * reaches only the Electron host `ah browser real-sites sign-in` starts for
 * itself, with its own fixed script ({@link parsePersonSignInOption}); a
 * durable instance's host refuses the option, so no agent script can ask for
 * this limit.
 */
export const MAX_PERSON_SIGN_IN_TIMEOUT_MS = 3_600_000;

/**
 * Environment variable that LOWERS {@link MAX_SCRIPT_TIMEOUT_MS} (a positive
 * integer of milliseconds), so a test can show that a sign-in run outlasts
 * the general limit without waiting five minutes. A value at or above the
 * built-in limit, or one that is not a positive integer, is ignored: it can
 * never raise any limit, and it does not touch the sign-in limit.
 */
export const SCRIPT_TIMEOUT_LIMIT_ENV = 'AH_AUTOMATION_MAX_SCRIPT_TIMEOUT_MS';

/**
 * The largest `options.timeoutMs` a `sessionEvalScript` call may ask for:
 * {@link MAX_PERSON_SIGN_IN_TIMEOUT_MS} for a sign-in run (`personSignIn`
 * parsed from the same call), else {@link MAX_SCRIPT_TIMEOUT_MS}, lowered by
 * {@link SCRIPT_TIMEOUT_LIMIT_ENV} when that names a smaller limit.
 */
export function maxScriptTimeoutMs(
  personSignIn: boolean,
  env: Readonly<Record<string, string | undefined>> = process.env,
): number {
  if (personSignIn) return MAX_PERSON_SIGN_IN_TIMEOUT_MS;
  const raw = env[SCRIPT_TIMEOUT_LIMIT_ENV];
  const lowered = raw !== undefined && /^[1-9][0-9]*$/.test(raw) ? Number(raw) : undefined;
  return lowered !== undefined && lowered < MAX_SCRIPT_TIMEOUT_MS ? lowered : MAX_SCRIPT_TIMEOUT_MS;
}

/**
 * The policy that decides one request of an Electron session, given the
 * instance deciding it (`decider`, the one whose window sent it or, for a
 * request no window owns, the session's latest agent-driven instance) and
 * whether that instance's own window sent it (`ownsRequest`): the
 * instance's sign-in widening (`personSignInPolicy`, set only while a
 * sign-in run's handoff waits on the person) for a request of its own
 * window, else the profile's configured modes. A request no window owns
 * (a service worker's) never gets the widening.
 */
export function requestSitePolicy(
  decider: {
    sitePolicy?: SitePolicy;
    personSignInPolicy?: SitePolicy;
    sitePackPolicy?: SitePolicy;
  },
  ownsRequest: boolean,
): SitePolicy | undefined {
  // A site pack's run confines every request the instance decides, its own
  // windows' and those no window owns (a service worker's) alike.
  if (decider.sitePackPolicy !== undefined) return decider.sitePackPolicy;
  return ownsRequest && decider.personSignInPolicy !== undefined
    ? decider.personSignInPolicy
    : decider.sitePolicy;
}

/**
 * The policy an agent-driven instance's own calls and navigations follow:
 * the site pack's while a pack's script runs ({@link sitePackPolicy}), else
 * the profile's modes.
 */
export function agentSitePolicy(instance: {
  sitePolicy?: SitePolicy;
  sitePackPolicy?: SitePolicy;
}): SitePolicy | undefined {
  return instance.sitePackPolicy ?? instance.sitePolicy;
}

// ============================================================================
// The operator's configuration (`siteModes` in metadata.json)
// ============================================================================

/** The `metadata.json` key holding the per-site modes (`SITE_MODES_KEY` in Rust). */
export const SITE_MODES_KEY = 'siteModes';

/**
 * Characters (with NUL, checked separately) the WHATWG host parser forbids in a host
 * (https://url.spec.whatwg.org/#forbidden-host-code-point), which the URL
 * parser would otherwise read as a delimiter (`@` as userinfo, a backslash
 * as a path) or strip (tab, newline) instead of rejecting. `/ ? #` and `:`
 * are handled before this check, with their own messages.
 */
const FORBIDDEN_HOST_CHARS = /[\t\n\r #/<>?@[\\\]^|]/;

const MODE_LIST = SITE_MODES.join(', ');

function parseConfigMode(value: unknown, label: string): SiteMode {
  if (typeof value !== 'string') {
    throw new SitePolicyError(`${label} must be a string, one of: ${MODE_LIST}`);
  }
  if (!isSiteMode(value)) {
    throw new SitePolicyError(`${label} '${value}' is not one of: ${MODE_LIST}`);
  }
  return value;
}

/**
 * Normalize one `site` entry as the operator wrote it (port of
 * `normalize_site` in crates/agent-browser-profiles/src/site_modes.rs; the
 * shared vectors' `policies` and `invalid_configs` keep the two identical).
 * Throws {@link SitePolicyError} with the reason, without the entry's label.
 */
export function normalizeSiteEntry(raw: string): string {
  const site = raw.trim();
  if (site === '') {
    throw new SitePolicyError('is empty');
  }
  if (site.includes('://') || /[/?#]/.test(site)) {
    throw new SitePolicyError(
      `'${site}' is not a URL: name the host only (for example \`shop.example\`)`,
    );
  }
  if (site.includes('*')) {
    throw new SitePolicyError(
      `'${site}' contains a wildcard: a site always covers its subdomains, so name the domain itself (\`shop.example\`)`,
    );
  }
  // A bare IPv6 address (`::1`) is accepted; the host parser takes only the
  // bracketed form. A zone id (`fe80::1%en0`) is not an address the URL
  // host parser accepts, so it falls through to the invalid-host error.
  const candidate = isIPv6(site) && !site.includes('%') ? `[${site}]` : site;
  const hasPort = candidate.startsWith('[')
    ? (() => {
        const close = candidate.indexOf(']');
        return close !== -1 && close < candidate.length - 1;
      })()
    : candidate.includes(':');
  if (hasPort) {
    throw new SitePolicyError(
      `'${site}' includes a port: a mode applies to the host on every port, so name the host only`,
    );
  }
  const invalid = new SitePolicyError(`'${site}' is not a valid host`);
  if (
    !candidate.startsWith('[') &&
    (FORBIDDEN_HOST_CHARS.test(candidate) || candidate.includes('\u0000'))
  ) {
    throw invalid;
  }
  let hostname: string;
  try {
    const parsed = new URL(`http://${candidate}/`);
    if (parsed.username !== '' || parsed.password !== '' || parsed.port !== '') throw invalid;
    hostname = parsed.hostname;
  } catch {
    throw invalid;
  }
  const host = normalizeParsedHostname(hostname);
  if (host === null) {
    throw new SitePolicyError(`'${site}' has an empty label`);
  }
  return host;
}

/**
 * Parse the raw `siteModes` value of a profile's `metadata.json`, accepting
 * the operator's spellings (port of `SitePolicy::from_config`). `undefined`
 * (the key is absent) is the unrestricted policy. Throws
 * {@link SitePolicyError} naming the bad entry.
 */
export function parseSiteModesConfig(raw: unknown): SitePolicy {
  if (raw === undefined) {
    return { default: 'agent', sites: [] };
  }
  if (typeof raw !== 'object' || raw === null || Array.isArray(raw)) {
    throw new SitePolicyError(`${SITE_MODES_KEY} must be an object`);
  }
  const obj = raw as Record<string, unknown>;
  const defaultMode =
    obj.default === undefined ? 'agent' : parseConfigMode(obj.default, `${SITE_MODES_KEY}.default`);
  let entries: unknown[] = [];
  if (obj.sites !== undefined) {
    if (!Array.isArray(obj.sites)) {
      throw new SitePolicyError(`${SITE_MODES_KEY}.sites must be an array`);
    }
    entries = obj.sites;
  }
  const sites: SiteModeRule[] = [];
  entries.forEach((entry, idx) => {
    const label = `${SITE_MODES_KEY}.sites[${idx}]`;
    if (typeof entry !== 'object' || entry === null || Array.isArray(entry)) {
      throw new SitePolicyError(`${label} must be an object`);
    }
    const fields = entry as Record<string, unknown>;
    if (fields.site === undefined) throw new SitePolicyError(`${label}.site is missing`);
    if (typeof fields.site !== 'string')
      throw new SitePolicyError(`${label}.site must be a string`);
    let site: string;
    try {
      site = normalizeSiteEntry(fields.site);
    } catch (error) {
      throw new SitePolicyError(`${label}.site ${(error as Error).message}`);
    }
    if (fields.mode === undefined) throw new SitePolicyError(`${label}.mode is missing`);
    const mode = parseConfigMode(fields.mode, `${label}.mode`);
    const source = parseRuleSource(fields.source, label);
    const previous = sites.findIndex(existing => existing.site === site);
    if (previous !== -1) {
      throw new SitePolicyError(
        `${label}.site '${site}' is a duplicate of ${SITE_MODES_KEY}.sites[${previous}]`,
      );
    }
    sites.push(makeRule(site, mode, source));
  });
  return { default: defaultMode, sites };
}

/** The name of a profile's metadata file (`METADATA_FILE_NAME` in Rust). */
export const PROFILE_METADATA_FILE = 'metadata.json';

/**
 * The per-site modes of the Agent Browser Profile at `profileRoot`, read
 * from its `metadata.json`; `undefined` when the profile restricts nothing
 * (no metadata file, no `siteModes`, or every mode `agent`).
 *
 * Fails closed: a metadata file that cannot be read or parsed, or a
 * malformed `siteModes` block, throws {@link SitePolicyError}, so a typo
 * never lifts a restriction.
 */
export function loadProfileSitePolicy(profileRoot: string): SitePolicy | undefined {
  const policy = loadProfileSiteModes(profileRoot);
  return policy === undefined || isUnrestrictedSitePolicy(policy) ? undefined : policy;
}

/**
 * The profile's `siteModes` block as written, even when it restricts
 * nothing (an all-`agent` block still names the sites the operator meant the
 * profile for); `undefined` without a metadata file or a block. Fails closed
 * as {@link loadProfileSitePolicy} does.
 */
export function loadProfileSiteModes(profileRoot: string): SitePolicy | undefined {
  const path = join(profileRoot, PROFILE_METADATA_FILE);
  let text: string;
  try {
    text = readFileSync(path, 'utf8');
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code === 'ENOENT') return undefined;
    throw new SitePolicyError(`${path} cannot be read: ${(error as Error).message}`);
  }
  let metadata: unknown;
  try {
    metadata = JSON.parse(text);
  } catch {
    throw new SitePolicyError(`${path} is not valid JSON`);
  }
  if (typeof metadata !== 'object' || metadata === null || Array.isArray(metadata)) {
    throw new SitePolicyError(`${path} is not a JSON object`);
  }
  const record = metadata as Record<string, unknown>;
  if (!Object.prototype.hasOwnProperty.call(record, SITE_MODES_KEY)) return undefined;
  let policy: SitePolicy;
  try {
    policy = parseSiteModesConfig(record[SITE_MODES_KEY] ?? null);
  } catch (error) {
    throw new SitePolicyError(
      `${path} has an invalid ${SITE_MODES_KEY} block: ${(error as Error).message}`,
    );
  }
  return policy;
}

/**
 * The profile directory owning a managed Chromium user-data directory
 * (`<profile>/browsers/chromium`, the layout of
 * specs/Agent-Browsers/Agent-Browser-Profiles.md), or `null` for any other
 * directory (a throw-away profile). Used by the real-Chromium launches,
 * which are given only that directory, to find the profile's site modes.
 *
 * The directory is identified by what it is on disk, not by how the caller
 * spelled it, because a miss here lifts every restriction: an existing
 * directory is resolved with `realpath(3)` (`realpathSync.native`), which
 * follows a symlink to the managed directory and, on a case-insensitive
 * file system (the macOS default), returns the on-disk case of
 * `<profile>/Browsers/Chromium`. The two names are then compared without
 * case, so on a case-sensitive file system a look-alike directory is
 * treated as a profile's (fail closed: its parent's modes apply, and a
 * parent without metadata restricts nothing).
 * https://nodejs.org/api/fs.html#fsrealpathsyncnativepath-options
 */
export function profileRootOfManagedChromiumDir(userDataDir: string): string | null {
  let chromium = resolve(userDataDir);
  try {
    chromium = realpathSync.native(chromium);
  } catch {
    // Not there (yet): nothing to follow, the spelling is all there is.
  }
  const browsers = dirname(chromium);
  if (
    basename(chromium).toLowerCase() !== 'chromium' ||
    basename(browsers).toLowerCase() !== 'browsers'
  ) {
    return null;
  }
  return dirname(browsers);
}
