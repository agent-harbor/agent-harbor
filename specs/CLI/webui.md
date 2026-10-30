# AH CLI: WebUI and Local Service

[← Back to CLI Overview](README.md)

---

## 8) Service and WebUI (local developer convenience)

### ah webui

```text
ah webui [OPTIONS]

DESCRIPTION
  Launch the local WebUI, served by this machine's resident daemon (started
  when none is running).

OPTIONS
  --host <ADDRESS>            Bind address (default: 127.0.0.1)
  --port <P>                  Port to serve WebUI on (default: the daemon allocates one from 3001)
  --open                      Open the WebUI in the browser, signed in with a one-time login link
  --login-url                 Print a one-time login URL instead of the bare URL
```

BEHAVIOR:

- `ah webui` always serves the WebUI of this machine's resident daemon: it
  connects to the running daemon (starting one when none runs, as every
  command that needs it does) and prints the URL the daemon serves the WebUI
  on. It takes no server option. Sessions on connected servers reach the local
  WebUI through the daemon, which follows every `[servers.<name>]` entry
  ([Remote-Mode.md §3](../Remote-Mode.md#3-connected-servers-mode-federated-architecture));
  a hub's own WebUI is served by that hub at its URL
  ([Self-Hosted-Fleet.md §3.9](../Self-Hosted-Fleet.md#39-browser-access-to-the-hubs-webui-optional)).
  An earlier draft of this page described a `--remote-server` option that
  pointed the WebUI at another server; the command never had one, and the
  daemon-brokered design above replaces it.
- The daemon's data endpoints (history) refuse a WebUI that has not signed in
  ([Sensitive-Data-Sources.md § Daemon authentication as implemented](../Sensitive-Data-Sources.md#daemon-authentication-as-implemented-sds5)).
  `--open` asks the daemon's control socket for a single-use login code (valid
  two minutes) and opens `/api/v1/auth/ui-login?code=…`, which sets an
  `HttpOnly`, `SameSite=Strict` session cookie. The link is handed to the
  browser through an owner-only redirect file, never on a command line.
  `--login-url` prints such a link for a browser on another display. Plain
  `ah webui` prints the bare URL; until the user signs in, the WebUI's
  history sidebar shows a notice naming `ah webui --open` instead of history.
- A hidden `--gui-token` flag prints `{"url": …, "token": …}` for the Electron
  GUI, which sends the token to the daemon's data endpoints itself.

---

[← Back to CLI Overview](README.md)
