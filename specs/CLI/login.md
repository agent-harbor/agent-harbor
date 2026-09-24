# AH CLI: Authentication and Platform Sessions

[← Back to CLI Overview](README.md)

---

## Authentication Commands (`ah login`, `ah logout`)

The authentication command group manages developer credentials and platform sessions. Under the **CLI Specifications vs. Domain Specifications Principle**, this document defines the command interface, terminal flows, exit codes, and flag precedence. For platform security, token vaults, and daemon sync mechanisms, see the authoritative domain specification: [Platform-Login-and-Credential-Sync.md](../Platform-Login-and-Credential-Sync.md).

### ah login

```text
ah login [OPTIONS]

DESCRIPTION
  Authenticate to the Agent Harbor platform. By default, executes an interactive
  OAuth2 / OIDC device authorization flow. In headless or CI environments, accepts
  an explicit token or API key.

OPTIONS
  --server <URL>               Target platform server URL (defaults to configured remote-server)
  --device                     Force OAuth2 device authorization flow (default)
  --web                        Open authentication flow in local system browser
  --api-key <KEY>              Authenticate directly with an issued API key
  --token <JWT>                Authenticate with a pre-existing bearer token
  --non-interactive            Fail if authentication requires human interaction
  --json                       Output session metadata as JSON upon successful login
```

BEHAVIOR:
- **Interactive Device Flow**: Displays verification URI and one-time user code, polling the server until granted or timed out.
- **Headless Mode**: When `--non-interactive` is passed, `--api-key` or `--token` must be supplied; otherwise exits with code 1.
- **Vault Persistence**: On success, cryptographic keys and tokens are locked in the OS secure enclave / local vault.

### ah logout

```text
ah logout [OPTIONS]

DESCRIPTION
  Revoke the active platform session, purge cached access tokens, and lock the local vault.

OPTIONS
  --server <URL>               Target server to invalidate the session on (default: all)
  --purge-credentials          Also delete local cached credentials and offline API keys
```

BEHAVIOR:
- Notifies the platform server to revoke the refresh token.
- Clears active token cache and signals the local resident daemon to unload platform session state.

---

[← Back to CLI Overview](README.md)
