# Agent Harbor NixOS Modules

This directory contains NixOS modules for deploying Agent Harbor services in production.

## Available Modules

### `ah-access-point` - Access Point Service

Production-ready systemd service for the Agent Harbor REST API server with multi-tenant support.

**Features:**
- Multi-tenant or single-user deployment modes
- PostgreSQL or SQLite database backends
- TLS/ACME integration for HTTPS endpoints
- Security hardening with systemd sandboxing
- Health check endpoints
- Secrets management via sops-nix
- Agent Client Protocol (ACP) gateway support

## Quick Start

### 1. Add to your NixOS configuration

```nix
# In your configuration.nix or flake.nix
{
  inputs.agent-harbor.url = "github:blocksense-network/agent-harbor";

  # ... in your NixOS configuration:
  imports = [
    agent-harbor.nixosModules.default
  ];
}
```

### 2. Basic single-user configuration (SQLite)

```nix
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    databaseUrl = "/var/lib/agent-harbor/db.sqlite";
    deploymentMode = "single-user";

    execution = {
      allowedWorkspacePrefixes = [ "/tmp/" "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
      fsSnapshotsEnabled = true;
    };
  };
};

# Optional: Open firewall port
networking.firewall.allowedTCPPorts = [ 3000 ];
```

### 3. Multi-tenant configuration (PostgreSQL)

```nix
# Enable PostgreSQL
services.postgresql = {
  enable = true;
  ensureDatabases = [ "agent_harbor" ];
  ensureUsers = [{
    name = "agent-harbor";
    ensureDBOwnership = true;
  }];
};

# Configure secrets with sops-nix
sops.secrets."agent-harbor/secrets" = {
  format = "dotenv";
  owner = "agent-harbor";
  group = "agent-harbor";
  mode = "0400";
};

# Enable access point service
services.agent-harbor.access-point = {
  enable = true;
  settings = {
    port = 3000;
    databaseUrl = "postgresql://agent-harbor@/agent_harbor?host=/run/postgresql";
    deploymentMode = "multi-tenant";

    execution = {
      allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
      sandboxEnabled = true;
    };

    acp = {
      enable = true;
      port = 8081;
    };
  };

  secretsFile = config.sops.secrets."agent-harbor/secrets".path;
};

# Set up reverse proxy with TLS
services.nginx = {
  enable = true;
  virtualHosts."api.example.com" = {
    enableACME = true;
    forceSSL = true;
    locations."/" = {
      proxyPass = "http://127.0.0.1:3000";
      proxyWebsockets = true;
    };
  };
};
```

### 4. Secrets file format

Create a secrets file at `/etc/secrets/agent-harbor.env` (encrypted with sops):

```bash
AH_JWT_SECRET=your-secret-key-here
AH_API_KEY=your-api-key-here
# Optional: Override database URL with credentials
AH_DATABASE_URL=postgresql://user:pass@host:port/dbname
```

## Configuration Options

### `services.agent-harbor.access-point`

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `enable` | bool | false | Enable the service |
| `package` | package | `pkgs.ah-rest-server` | Package to use |
| `settings.port` | port | 3000 | HTTP port |
| `settings.bindAddress` | string | null | Full bind address (overrides port) |
| `settings.databaseUrl` | string | `/var/lib/agent-harbor/db.sqlite` | Database URL |
| `settings.deploymentMode` | enum | auto-detected | "single-user" or "multi-tenant" |
| `settings.enableCors` | bool | false | Enable CORS headers |
| `secretsFile` | path | null | Path to secrets file (required for multi-tenant) |
| `tls.enable` | bool | false | Enable TLS/ACME |
| `tls.acmeHost` | string | null | Domain for ACME certificate |

### Execution Settings

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `settings.execution.allowedWorkspacePrefixes` | list | [] | Allowed workspace paths |
| `settings.execution.defaultAgent` | string | null | Default agent name |
| `settings.execution.defaultModel` | string | null | Default model name |
| `settings.execution.sandboxEnabled` | bool | true | Enable sandbox execution |
| `settings.execution.fsSnapshotsEnabled` | bool | true | Enable filesystem snapshots |

### ACP Gateway Settings

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `settings.acp.enable` | bool | false | Enable ACP gateway |
| `settings.acp.port` | port | 8081 | ACP WebSocket port |

### Rate Limiting

| Option | Type | Default | Description |
|--------|------|---------|-------------|
| `settings.rateLimit.requestsPerSecond` | int | 1 | Requests per second per IP |
| `settings.rateLimit.burstSize` | int | 10 | Burst size |

## Security Considerations

### Single-User Mode
- No JWT authentication required for default tenant
- All requests scoped to tenant zero
- Suitable for personal/development use
- Should not be exposed to public internet

### Multi-Tenant Mode
- Requires JWT authentication for all endpoints
- Tenant ID extracted from JWT claims
- Must configure `secretsFile` with `AH_JWT_SECRET`
- Recommended for production deployments

### Hardening
The service runs with extensive systemd security hardening:
- DynamicUser disabled (uses dedicated service user)
- NoNewPrivileges enabled
- ProtectSystem=strict
- Private /tmp and /dev
- Restricted system calls
- No capabilities
- Read-only root filesystem (except state directory)

## Testing

### NixOS VM Test

Run the comprehensive VM test:

```bash
# Build the test
nix build .#checks.x86_64-linux.ah-access-point-test

# Run interactively
nix run .#checks.x86_64-linux.ah-access-point-test.driverInteractive
```

The test verifies:
- Service starts in both single-user and multi-tenant modes
- Database files are created correctly
- Health check endpoints respond
- JWT authentication is enforced in multi-tenant mode
- PostgreSQL backend works correctly
- ACP gateway is accessible when enabled

### Manual Testing

Start the service:
```bash
sudo systemctl start agent-harbor-access-point.service
```

Check status:
```bash
sudo systemctl status agent-harbor-access-point.service
```

View logs:
```bash
sudo journalctl -u agent-harbor-access-point.service -f
```

Test health endpoint:
```bash
curl http://localhost:3000/healthz
```

## Building the Package

Build the ah-rest-server binary:
```bash
nix build .#ah-rest-server
```

Run directly:
```bash
nix run .#ah-rest-server -- --help
```

## Deployment Examples

### Single Server Deployment

```nix
{
  services.agent-harbor.access-point = {
    enable = true;
    settings = {
      port = 3000;
      deploymentMode = "multi-tenant";
      execution.allowedWorkspacePrefixes = [ "/var/lib/agent-harbor/workspaces/" ];
    };
    secretsFile = config.sops.secrets."agent-harbor/secrets".path;
  };

  # Automatic workspace cleanup
  systemd.tmpfiles.rules = [
    "d /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
    "Z /var/lib/agent-harbor/workspaces 0750 agent-harbor agent-harbor - -"
  ];
}
```

### With Monitoring

```nix
{
  services.agent-harbor.access-point.enable = true;

  # Prometheus metrics (if implemented)
  services.prometheus.scrapeConfigs = [{
    job_name = "agent-harbor";
    static_configs = [{
      targets = [ "localhost:3000" ];
    }];
  }];
}
```

## Troubleshooting

### Service won't start

Check logs:
```bash
sudo journalctl -u agent-harbor-access-point.service -n 100
```

Verify configuration:
```bash
nix eval .#nixosConfigurations.yourhost.config.services.agent-harbor.access-point
```

### Database connection errors

Check database permissions:
```bash
ls -la /var/lib/agent-harbor/
sudo -u agent-harbor psql -d agent_harbor -c '\dt'
```

### JWT authentication errors

Verify secrets file is loaded:
```bash
sudo systemctl show agent-harbor-access-point.service --property=EnvironmentFile
```

Check if secret is accessible:
```bash
sudo -u agent-harbor cat /path/to/secrets/file
```

## References

- [Multi-Tenant Access Point Specification](../../../specs/Public/Multi-Tenant-Access-Point.status.org)
- [Database Schema Documentation](../../../specs/Public/Proposed-Database-Schema.md)
- [Agent Harbor Documentation](../../../README.md)
- [NixOS Module Options](https://search.nixos.org/options)

## Contributing

When modifying the NixOS module:
1. Update the module code in `ah-access-point.nix`
2. Add/update tests in `tests/ah-access-point-test.nix`
3. Update this README with new options/examples
4. Run the VM test to verify changes
5. Test deployment on a real NixOS system

## License

Copyright 2025 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only
