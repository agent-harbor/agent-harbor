# Threat audit: the remote LLM proxy (tm-llm-proxy), 2026-12-11

<!-- cspell:ignore webpki -->

Scope: `llm-api-proxy serve-remote` and its clients, as deployed for the fleet.
Code and configuration reading only: nothing was built, run or probed.

## Commits read

- agent-harbor `agents` @ ca3400bf8985f3da317294256e5e3c94f5c098b1
- infra `live` @ ffa37bf72016bc74c4dfcfc1299ff130a5fd99ad (moved past the briefed d3539c810a)
- dotfiles @ e6ad05d57abbe135d13aaf1adb22f1ed2fdad616

## Method

There were two code readers and one deployment reader. Every finding below was
re-read at its citations by a second reader before it was filed. Duplicates were
checked against `issues/` and the shared claims ledger, including the prior audit
tm-ah-proxy (2026-12-10).

## Filed (provisional)

| Tracker | Severity | Issue                                                                                                            |
| ------- | -------- | ---------------------------------------------------------------------------------------------------------------- |
| #652    | high     | tracked as #652                                                                                                  |
| #654    | medium   | `issues/2026-12-11-serve-remote-bounds-neither-unauthenticated-connections-nor-token-introspections.org`         |
| #655    | medium   | `issues/2026-12-11-a-tunnel-request-reserves-its-declared-body-size-before-any-check-and-without-a-deadline.org` |
| #656    | medium   | `issues/2026-12-11-the-periodic-revalidation-of-open-device-tokens-answers-from-the-token-cache.org`             |
| #657    | low      | `issues/2026-12-11-session-affinity-records-have-no-owner-so-any-device-can-rebind-another-devices-session.org`  |
| #658    | low      | `issues/2026-12-11-serve-remote-never-prunes-closed-capture-sessions-or-session-affinity-records.org`            |

## Deployment findings (reported to the audit manager; not filed here)

- tracked as #653
- tracked as #659

## Deferred / not filed

- The static token-digest and `token-hashes` access-list files are read
  without the owner and mode check that the admin and service token files
  get (`remote/auth.rs` `StaticTokenVerifier::from_file`, `admin.rs`
  `read_token_hashes`). This is LATENT: it is not the deployed verifier.
- `POST /api/v1/llm-proxy/device-tokens` takes the device id from the
  caller. Any authenticated full principal can issue a token naming any
  device id, so per-device attribution and revocation rest on the caller's
  honesty. SDK tokens cannot reach this route. Low; not confirmed against a
  spec requirement.
- Upstream `Set-Cookie`, `cookie`, `openai-project` and `x-goog-user-project`
  are passed through by serve-remote, but the local proxy drops some of
  them. No authenticating cookie was found on an allowed route.

## Surfaces read and found sound

- Client authentication. The only proof is the `Proxy-Authorization` device
  token, checked before the body, the route or any dial. Admin tokens are
  refused on device endpoints. Capture sessions are bound to device id plus
  token digest for use, reload, the records read and the shim channel. When
  the server is unreachable, tokens keep only their last good answer
  (decision Q117), and a negative answer is never treated as an outage.
- Admin surface. It is loopback-only in the deployment and serves only
  `/status` and `/metrics`. The token comes from an owner-only file and is
  compared by digest. Credential import and refresh are local
  `ah credentials` operations.
- Credential storage. The proxy never receives the vault passphrase. Held
  logins are files with mode 0600 in 0700 directories, written by
  exclusive-create and rename. Credential types redact `Debug`.
  `Proxy-Authorization` is never forwarded upstream. Devices receive
  placeholders only.
- Capture. serve-remote writes no bodies. It writes `requests.jsonl` (query
  stripped), `events.jsonl` and `session.json` with mode 0600 and no-follow.
  Retention is covered by the issue above.
- Upstream TLS. The proxy uses rustls with built-in roots, adds extra roots
  only by operator flag, and has no invalid-certificate bypass. The
  WebSocket connector uses webpki roots.
- SSRF. CONNECT refuses unrouted hosts. The base-URL prefix rejects
  `//`, backslashes and origin change. Route-origin pinning runs after URL
  rewrites on HTTP/1.1, HTTP/2 and WebSocket. The auth-host issuer fetch
  follows no redirects. The relay validates its CONNECT target. Redirect
  following with the injected credential was filed on 2026-12-10.
- Parsers (SNI, Connect/protobuf, chunked, JSON spans) are bounds-checked.
  serve-remote disables injection, shielding and the spend gate.
- Listener and CA. The listener uses TLS 1.2/1.3 and HTTP/1.1 only. The CA
  is name-constrained, with the constraint critical. The CA key is held in
  the OS store, a systemd credential, or an owner-checked file. Clients pin
  the CA by fingerprint and trust only it, without an environment proxy or
  redirects.
- Client token store. The directory is 0700 and the file 0600, with uid
  checks. The token reaches the relay over a FIFO. Otherwise tracked as #652.

## Related, already recorded (cited, not refiled)

- #74, #276 and #557 (SSRF guards). #538 (fleet daemons unauthenticated).
  #550. #628 and #629.
- The 2026-12-10 records of the prior audit (tm-ah-proxy). These cover the
  relay without an access key, the Cloud Code allowlist, the open WebSocket
  after revocation, redirects carrying the credential, the introspection
  client honouring `HTTP(S)_PROXY`, the unauthenticated `/prepare-session`,
  the capture directory under shared `/tmp`, and capabilities in health.
