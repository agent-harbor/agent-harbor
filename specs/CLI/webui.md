# AH CLI: WebUI and Local Service

[← Back to CLI Overview](README.md)

---

## 8) Service and WebUI (local developer convenience)

### ah webui

```text
ah webui [OPTIONS]

DESCRIPTION
  Launch the local WebUI (starts an access point daemon when no remote server is provided).

OPTIONS
  --bind <ADDRESS>            Bind address (default: 127.0.0.1)
  --port <P>                  Port to serve WebUI on
  --max-concurrent-tasks <N>  Maximum concurrent tasks (default: auto-detect)
  --open                      Open the WebUI in the browser, signed in with a one-time login link
  --login-url                 Print a one-time login URL instead of the bare URL
```

BEHAVIOR:

- If `--remote-server` is not provided, `ah webui` starts a local server daemon
  in‑process (same code path as `ah server`) and points the WebUI at it.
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
