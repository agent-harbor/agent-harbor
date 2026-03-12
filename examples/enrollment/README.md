# Enrollment Configuration Examples

This directory contains example configurations for executor enrollment with different identity providers.

## Files

- `dev-local.sh` - Local development setup with self-signed certificates
- `files-provider.sh` - Production setup using file-based certificates
- `spiffe-provider.sh` - Production setup with SPIRE
- `vault-provider.sh` - Enterprise setup with HashiCorp Vault
- `nixos-spire.nix` - NixOS configuration for SPIRE deployment

## Quick Start

### Local Development

```bash
# Start access point and executor with dev identity
./dev-local.sh
```

### Production with Files

```bash
# Generate certificates and start services
./files-provider.sh
```

### Production with SPIRE

```bash
# Requires running SPIRE server and agent
./spiffe-provider.sh
```

See the [Enrollment Guide](../../apps/docs.agent-harbor.com/app/guides/workflows/enrollment/page.mdx) for detailed documentation.
