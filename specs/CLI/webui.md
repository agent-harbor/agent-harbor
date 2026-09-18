# AH CLI: WebUI and Local Service

[← Back to CLI Overview](README.md)

---

### 8) Service and WebUI (local developer convenience)

#### ah webui

```text
ah webui [OPTIONS]

DESCRIPTION
  Launch the local WebUI (starts an access point daemon when no remote server is provided).

OPTIONS
  --bind <ADDRESS>            Bind address (default: 127.0.0.1)
  --port <P>                  Port to serve WebUI on
  --max-concurrent-tasks <N>  Maximum concurrent tasks (default: auto-detect)
```

BEHAVIOR:

- If `--remote-server` is not provided, `ah webui` starts a local server daemon
  in‑process (same code path as `ah server`) and points the WebUI at it.



---
[← Back to CLI Overview](README.md)
