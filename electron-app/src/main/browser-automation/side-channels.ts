/**
 * Copyright 2026 Schelling Point Labs Inc
 * SPDX-License-Identifier: AGPL-3.0-only
 *
 * The network a page of an agent-driven window can reach without a web
 * request, and how the Electron automation host closes it
 * (specs/Browser-Automation/Browser-Command.md § Site modes, "Side channels";
 * specs/Extensions.md § "Site packs", SITE-AREQ3).
 *
 * Site modes and a site pack's domains are enforced on web requests
 * (`webRequest.onBeforeRequest`, the navigation gate, the window-open
 * handler, the `goto`/`fetch` pre-checks). Three things a page can make
 * Chromium do reach the network without one:
 *
 * - **WebRTC.** An `RTCPeerConnection` gathers ICE candidates: STUN and
 *   TURN over UDP to any server the page names, UDP to any peer candidate
 *   it is given, and TCP (TURN over TCP or TLS, ICE-TCP) the same way. None
 *   of it is a web request, nor governed by the page's CSP (Chromium does
 *   not implement CSP's `webrtc` directive).
 *   - UDP: every webContents of the automation host gets the WebRTC IP
 *     handling policy `disable_non_proxied_udp` ({@link AGENT_WEBRTC_IP_HANDLING_POLICY}),
 *     which makes the renderer's port allocator gather no UDP candidate,
 *     STUN or UDP relay at all. It is the webContents' renderer preference,
 *     so it holds in every frame and realm of the page (an iframe's fresh
 *     global included), which a page script removing `RTCPeerConnection`
 *     would not.
 *     https://www.electronjs.org/docs/latest/api/web-contents#contentssetwebrtciphandlingpolicypolicy
 *   - TCP: what remains goes through the session's proxy resolution as an
 *     `https://host:port` URL, so an HTTP proxy receives it as a `CONNECT`
 *     tunnel, exactly like a page's HTTPS. The tunnel cannot be told apart
 *     from a page's by its scheme or host, so the session's egress proxy
 *     (`egress-proxy.ts`) admits a tunnel only to a host and port that one of
 *     the session's own web requests, already admitted by the session's
 *     request gate, named shortly before ({@link TunnelTickets}). A peer
 *     connection opens no web request, so it gets no tunnel. While a site
 *     pack's script runs on the session, a tunnel must also go to a host
 *     inside the pack's declared domains, ticket or not
 *     ({@link packTunnelRefusal}), and the host lets no other instance share
 *     the session for the run (`automation-rpc.ts`), so no request the pack
 *     does not govern can issue a ticket the pack's page could use.
 * - **DNS prefetch.** `<link rel=dns-prefetch>` (and an anchor's implicit
 *   prefetch) resolves a name with no request: Blink's
 *   `DNSPrefetchingEnabled` setting is off in the automation host
 *   ({@link AUTOMATION_BLINK_SETTINGS}).
 *   https://source.chromium.org/chromium/chromium/src/+/main:third_party/blink/renderer/core/loader/preload_helper.cc
 * - **Preconnect.** `<link rel=preconnect>` makes Electron emit the
 *   session's `preconnect` event and nothing else: Electron opens no socket
 *   for it unless the app calls `session.preconnect`, which the host never
 *   does. https://www.electronjs.org/docs/latest/api/session#event-preconnect
 *
 * Pure: no Electron import, unit-tested in `__tests__/side-channels.test.ts`.
 */

import { siteModeForUrl, type SitePolicy } from './site-modes';

/**
 * The WebRTC IP handling policy of every webContents the automation host
 * creates: no UDP that does not go through a proxy, which Chromium's HTTP
 * and SOCKS proxies never carry, so no UDP at all.
 * https://www.electronjs.org/docs/latest/api/web-contents#contentssetwebrtciphandlingpolicypolicy
 */
export const AGENT_WEBRTC_IP_HANDLING_POLICY = 'disable_non_proxied_udp' as const;

/**
 * Chromium's `--blink-settings` value for the automation host: no DNS
 * prefetch. Every renderer of the process applies the switch to its Blink
 * settings (`WebView::ApplyCommandLineToSettings`), and no webContents
 * preference Electron exposes sets this one, so no page or window turns it
 * back on.
 * https://source.chromium.org/chromium/chromium/src/+/main:content/public/common/content_switches.cc (kBlinkSettings)
 * https://source.chromium.org/chromium/chromium/src/+/main:third_party/blink/renderer/core/frame/settings.json5 (DNSPrefetchingEnabled)
 */
export const AUTOMATION_BLINK_SETTINGS = 'dnsPrefetchingEnabled=false';

/**
 * The Chromium switches of the automation host that close a page's side
 * channels (module docs), as `[name, value]` pairs for
 * `app.commandLine.appendSwitch`. Appended before the app is ready, only in
 * automation mode: a person's own Agent Harbor window is another process.
 * https://www.electronjs.org/docs/latest/api/command-line#commandlineappendswitchswitch-value
 */
export function automationSideChannelSwitches(): Array<[string, string]> {
  return [['blink-settings', AUTOMATION_BLINK_SETTINGS]];
}

/**
 * How long a web request's admission lets the proxy open a tunnel to its
 * host and port. Chromium dials a request's connection right after the
 * request gate admits it; the margin covers a request queued behind a busy
 * connection pool. Every admitted request renews it.
 */
export const TUNNEL_TICKET_TTL_MS = 120_000;

/** Above this many tickets, expired ones are dropped as new ones are issued. */
const PRUNE_THRESHOLD = 1024;

const DEFAULT_PORTS: Readonly<Record<string, number>> = {
  'http:': 80,
  'ws:': 80,
  'https:': 443,
  'wss:': 443,
};

/**
 * The tunnel key of a web URL: `host:port`, the host as the WHATWG URL parser
 * serializes it (lowercase, punycode) without IPv6 brackets, the port the
 * scheme's default when the URL names none. `null` for any other scheme or
 * an unparsable URL.
 */
export function tunnelKeyForUrl(url: string): string | null {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return null;
  }
  const defaultPort = DEFAULT_PORTS[parsed.protocol];
  if (defaultPort === undefined || parsed.hostname === '') return null;
  const port = parsed.port === '' ? defaultPort : Number(parsed.port);
  return tunnelKey(parsed.hostname, port);
}

/** The tunnel key of a `CONNECT` target (`egress-proxy.ts` `parseAuthority`). */
export function tunnelKey(host: string, port: number): string {
  return `${host.replace(/^\[|\]$/g, '').toLowerCase()}:${port}`;
}

/**
 * The tunnels one Electron session may open (module docs): a ticket per
 * `host:port` a web request of the session named, issued by the session's
 * request gate when it admits the request and valid for
 * {@link TUNNEL_TICKET_TTL_MS}. A `CONNECT` with no valid ticket did not
 * come from a web request: it is a WebRTC peer connection's TCP, which the
 * proxy refuses.
 */
export class TunnelTickets {
  private readonly issued = new Map<string, number>();

  constructor(
    private readonly ttlMs: number = TUNNEL_TICKET_TTL_MS,
    private readonly now: () => number = Date.now,
  ) {}

  /** The request gate admitted a request for `url`. Other schemes are ignored. */
  issue(url: string): void {
    const key = tunnelKeyForUrl(url);
    if (key === null) return;
    const at = this.now();
    if (this.issued.size >= PRUNE_THRESHOLD) {
      for (const [stale, issuedAt] of this.issued) {
        if (at - issuedAt > this.ttlMs) this.issued.delete(stale);
      }
    }
    this.issued.set(key, at);
  }

  /** Whether a tunnel to `host`:`port` follows a request the gate admitted. */
  admits(host: string, port: number): boolean {
    const issuedAt = this.issued.get(tunnelKey(host, port));
    return issuedAt !== undefined && this.now() - issuedAt <= this.ttlMs;
  }

  /**
   * Forget every ticket: a site pack's run starts with none, so a host the
   * profile allowed before the run is no tunnel for the pack's pages.
   */
  clear(): void {
    this.issued.clear();
  }

  /**
   * The refusal of a tunnel to `host`:`port` without a ticket, or `null`
   * (the `admitsTunnel` of `EgressProxyOptions`).
   */
  tunnelRefusal(host: string, port: number): string | null {
    return this.admits(host, port)
      ? null
      : `no web request of the session opened it (a page's WebRTC or another connection ` +
          `the site modes never decided)`;
  }
}

/**
 * The refusal of a tunnel to `host`:`port` while a site pack's script runs on
 * the session, or `null`. `packPolicy` is the running pack's policy
 * (`sitePackPolicy` in `site-modes.ts`; `undefined` when no pack runs, and
 * then nothing is refused here). A host no declared domain covers is outside
 * the pack, whatever ticket the session holds for it: a ticket says that one
 * of the session's web requests named the host, not that the pack's
 * confinement admitted that request. A declared domain the profile makes
 * operator-only is inside the pack; its requests are refused by the request
 * gate, so it gets no ticket either.
 */
export function packTunnelRefusal(
  packPolicy: SitePolicy | undefined,
  host: string,
  port: number,
): string | null {
  if (packPolicy?.pack === undefined) return null;
  const bare = host.replace(/^\[|\]$/g, '');
  const authority = bare.includes(':') ? `[${bare}]` : bare;
  const matched = siteModeForUrl(packPolicy, `https://${authority}:${port}/`);
  // Every declared domain has a rule in a pack's policy, so a host no rule
  // covers (or one the rules cannot be matched against) is outside the pack.
  if (matched !== null && matched.site !== null) return null;
  return (
    `${bare} is outside the domains site pack ${packPolicy.pack.name} declares, and the ` +
    `pack's script is running on the session (a page's WebRTC or another connection the ` +
    `pack's confinement never decided)`
  );
}

/**
 * The tunnel decision of a session's egress proxy (`admitsTunnel` of
 * `EgressProxyOptions`): refused outside a running site pack's domains
 * ({@link packTunnelRefusal}), then refused without a ticket
 * ({@link TunnelTickets.tunnelRefusal}); `null` admits it.
 */
export function sessionTunnelRefusal(
  tickets: TunnelTickets,
  packPolicy: SitePolicy | undefined,
  host: string,
  port: number,
): string | null {
  return packTunnelRefusal(packPolicy, host, port) ?? tickets.tunnelRefusal(host, port);
}
