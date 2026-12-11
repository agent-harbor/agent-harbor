# Threat-model audit: tm-ah-webui-client (WebUI client side), 2026-12-10

<!-- cspell:ignore noopener nosniff Shiki clickjacked neutralised -->

Session `tm-ah-webui-client`, run by audit-mgr at cloud-mgr's direction. It
covers the browser side of the WebUI: how agent output, transcripts, tool
results, member chat and hub-supplied data are rendered, and the headers the
server sends with them. The server side (sign-in, sessions, CSRF, cookies, SSR)
was tm-ah-webui's.

The brief named `agents` @ `455b516656`. The local mirror's tip when the audit
started was `03a320114c304f329c827d5f817bef74ae42770a`, of which `455b516656`
is an ancestor. Everything here is read and cited at `@03a320114c`. The mirror
was re-fetched before filing and the tip had not moved.

Method: light mode. Code reading only, with `rg` over a sparse checkout and
`git show` / `git grep` at the tip. Nothing was built, run or tested, and no
live host was probed. Two sub-agents worked at a time:

- one swept URL-valued sinks, other HTML sinks and client token storage;
- independent re-readers checked each candidate before it was filed.

Each finding was de-duplicated against `issues/` and audit-mgr's claim
ledger (`audit-claim check`), then claimed (`audit-claim add` / `update`). No
spec or code was edited.

## Surfaces read

- `webui/shared/src/components/markdown/`: `render-markdown.ts`, `Markdown.tsx`,
  `safe-url.ts` (marked, raw HTML escaped, `classifyHref`, DOMPurify, Shiki
  re-sanitized).
- `webui/shared/src/components/task-details/DiffViewer.tsx` and
  `webui/shared/src/lib/syntax-highlighter.ts` (Shiki HTML via `innerHTML`).
- Feedback: `webui/app/src/components/task-details/{FeedbackFormFrame,FeedbackResponse,FeedbackFullScreen,feedback-attachments,OpenQuestions}.tsx`,
  `webui/shared/src/lib/feedback-postmessage.ts`,
  `webui/shared/src/viewmodel/feedback-presentation-vm.ts`,
  `crates/ah-rest-server/src/handlers/feedback.rs` (CSP, links).
- Iframes: `webui/shared/src/components/remote-view/RemoteViewPanel.tsx`,
  `webui/app/src/pages/credentials/CredentialsPageView.tsx`,
  `crates/ah-rest-server/src/handlers/{novnc_proxy,remote_view}.rs`,
  `crates/ah-rest-server/src/handoff_view_proxy.rs`.
- Headers: `crates/ah-rest-server/src/webui_assets.rs` (CSP, XFO, referrer and
  permissions policy), `crates/ah-rest-server/src/server.rs` (layers, routes).
- Terminal: `webui/app/src/components/task-details/TerminalPanel.tsx`
  (links, OSC handling, WebSocket).
- Navigation: `webui/app/src/lib/auth-redirect.ts`, `routes/auth/*`,
  `components/task-details/OpenInIdeButton.tsx`, `contexts/DraftContext.tsx`,
  `pages/home/HomePageView.tsx`, `pages/notes/*`.
- Plugins: the WebUI plugin components, the plugin host's browser code and
  the server's plugin relay.
- Storage and transport: `webui/shared/src/services/{storage,sse-manager}.ts`,
  `js-libs/rest-client/src/client.ts` (cookie and CSRF transport, WebSocket and
  SSE URLs), `webui/admin/src/adminApiClient.ts`, and every
  `localStorage` / `sessionStorage` / IndexedDB write in `webui/`.
- Service worker: `webui/app/pwa/sw.js`.
- SSR: `webui/app/src/entry-server.tsx`.
- Electron, only where it loads the WebUI: `electron-app/src/main/index.ts`
  (main window `webPreferences`, window-open handling, IPC handlers),
  `electron-app/src/main/external-links.ts`, `electron-app/src/renderer/preload.ts`,
  `electron-app/src/main/onboarding-wizard/wizard-window.ts`.
- SWEEP (brief): `rg 'dangerouslySetInnerHTML|innerHTML|set:html|marked\(|markdown|DOMPurify|sanitize|href=\{|javascript:|postMessage|addEventListener\(.message|localStorage|sessionStorage' webui electron-app/src`,
  and `rg -i 'content-security-policy|x-frame|frame-ancestors' crates/ah-rest-server/src webui`.
  Every hit was read.

## Model and spec sections checked

- `docs/Security-Review-Threat-Model.md`: every section. **It has no browser
  surface.** No asset, trust boundary, actor or invariant covers content
  rendered in the WebUI, the headers it is served with, or the WebUI's own
  credentials. Its one browser item is "browser-rendered errors" on the CLI's
  loopback callback. This is a missing-attack-path (b) finding against the
  model as a whole. Every finding below was judged against the specs instead.
- `specs/Agent-Feedback.md` § Iframe rendering and the postMessage protocol.
- `specs/REST-Service/API.md` § feedback content (5838-5850).
- `specs/WebUI-PRD.md` (file-path links, 1918); `specs/Clickable-Identifiers.md` (522).

## Findings filed

1. a security record held until its fix lands
2. a security record held until its fix lands

## Deferred (ranked)

1. **Agent-set URLs become hrefs with no scheme check** (low, defence in depth).
   Confirmed as a defect, but not exploitable today.
   - Where: feedback _option_ attachments of type `url`
     (`FeedbackResponse.tsx:213-222`, reached with no `contentUrl` because
     `build_feedback_links`, `feedback.rs:123-142`, counts only top-level
     attachments), and the Manager conversation's `originEvent.url`
     (`HomePageView.tsx:199-210`, server only trims it,
     `manager_conversations.rs:484`).
   - Neither the server (`ah-rest-api-contract/src/types.rs:14378-14383`) nor
     the client checks the scheme, though `Agent-Feedback.md:223` and the
     contract doc say "https:// or relative".
   - Why it doesn't run: both links are `target=_blank rel=noopener`, so the
     new window has an opaque origin and a `javascript:` URL does not run in
     Chromium, Firefox or WebKit. The annotatable iframe sink is sandboxed
     without `allow-same-origin`, and Electron denies non-http(s) URLs.
   - When it becomes live: if `target`/`rel` is dropped, the URL is shown in an
     in-app preview, or the frame gains `allow-same-origin`.
   - Fix: `classifyHref`/`safeHttpUrl` on both, and the same check in
     `validate_contract`. Claim marked LEDGER-ONLY.
2. **WebUI CSP**: HELD, fix pending. <!-- 4b: neutralised -->
3. **Electron main window**: HELD, fix pending. <!-- 4b: neutralised -->
4. **noVNC proxy**: HELD, fix pending. <!-- 4b: neutralised -->
5. **Device-approval page shows a device name and fingerprint taken from the
   URL** (`device-verification-page-vm.ts:55-60`). Already claimed by
   tm-ah-webui as LEDGER-ONLY (claim 2410); not refiled.
6. **Admin plane operator bearer in `sessionStorage['ah_operator_token']`**
   (`webui/admin/src/adminApiClient.ts:49-70`; low). Any script on the admin
   origin can read it. Nothing in the repo writes it today.
7. **Audit-log CSV export does not neutralise leading `=`/`+`/`-`/`@`**
   (`webui/app/src/components/admin/AuditLogViewer.tsx:234-237`; low). Agent
   file paths and reasons go into the cells. Most paths are absolute, so the
   agent rarely controls the first character.
8. **Notes links**: HELD, fix pending. <!-- 4b: neutralised -->
9. **`LivePluginInbox` `window.open(action.href)` is unchecked**
   (`LivePluginInbox.tsx:197-202`). It uses `noopener` and is mounted only in
   Storybook and stand-ins. Latent.
10. **The labs call demo sends microphone audio to any `?server=wss://`**
    (`call-demo-page-vm.ts:202-210`). Labs builds only.
11. **Plugin host**: HELD, fix pending. <!-- 4b: neutralised -->

## Checked and found sound

- Markdown (chat, transcripts, plans): raw HTML is escaped by the renderer.
  Links are limited to http(s), mailto and `#fragment`. Images become
  placeholders that link out. DOMPurify runs with a tag and attribute
  allowlist. Shiki output is sanitized again.
- DiffViewer: Shiki escapes token text, so splitting its output on
  `<span class="line">` cannot be driven by file content.
- Feedback iframes: `sandbox="allow-scripts"` (no same-origin, popups or top
  navigation). Content is served with a `sandbox allow-scripts` CSP and
  nosniff, so a top-level visit is sandboxed too. The postMessage handler
  checks origin `null` and that `event.source` is that frame's window. A
  top-level feedback attachment `src` that is not http(s) or data is treated as
  relative and placed under the content link.
- WebUI pages: `frame-ancestors 'none'` and `X-Frame-Options: DENY`, so approval
  buttons cannot be clickjacked by framing; `object-src 'none'`,
  `base-uri 'none'`, `connect-src 'self'`; `Referrer-Policy: same-origin`.
- Tokens: the WebUI authenticates with an HttpOnly session cookie. A CSRF
  mirror cookie is readable by design. There are no bearer, refresh, share or
  API tokens in web storage. WebSocket and SSE authenticate by cookie, with no
  token in the URL.
- Terminal: links are http(s) only, there is no OSC 52 clipboard handler, and
  no xterm `linkHandler` allows other schemes.
- Post-login `next` (`isSafeRedirectPath`), OpenInIdeButton (fixed
  `agent-harbor://` scheme, encoded), router `navigate` targets.
- Service worker: does not cache `/api/`; a push notification URL is reduced to
  a same-origin path.
- Electron main window: `contextIsolation: true`, `nodeIntegration: false`.
  New windows are denied, and only http(s) without userinfo goes to
  `shell.openExternal`.

## What could not be checked

- The hosted front door (`front_door_layer`) is in the `platform` submodule,
  which is not in this checkout. Its headers, and the real hosted session
  cookie's `SameSite`, were not read.
- Browser behaviour was reasoned from the HTML Standard and known engine
  behaviour, not tested, in particular `javascript:` under
  `target=_blank rel=noopener`.
- xterm.js 5.5.0's default OSC 8 handler was taken as http(s)-only from
  upstream documentation; the package source is not vendored.
- How plugins are installed and vetted (the marketplace) was not reviewed.
