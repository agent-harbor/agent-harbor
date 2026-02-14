# Docker Packaging for Agent Harbor

This directory contains Docker-related configuration and examples for running Agent Harbor in containers.

## Quick Start

```bash
# Pull the latest image
docker pull ghcr.io/blocksense-network/agent-harbor:latest

# Run ah --version
docker run --rm ghcr.io/blocksense-network/agent-harbor:latest --version

# Start the WebUI on port 3000
docker run -d -p 3000:3000 ghcr.io/blocksense-network/agent-harbor:latest webui --host 0.0.0.0

# Run with docker-compose
docker compose up
```

## Files

- `docker-compose.yml` - Example Docker Compose configuration with multiple service profiles

## Multi-Architecture Support

The Agent Harbor Docker image is built for both `amd64` (x86_64) and `arm64` (Apple Silicon, AWS Graviton) architectures. Docker will automatically pull the correct image for your platform.

To explicitly pull a specific architecture:

```bash
# Pull amd64 variant
docker pull --platform linux/amd64 ghcr.io/blocksense-network/agent-harbor:latest

# Pull arm64 variant
docker pull --platform linux/arm64 ghcr.io/blocksense-network/agent-harbor:latest
```

## Image Contents

The Docker image includes:

- `ah` - The Agent Harbor CLI
- `ah-fs-snapshots-daemon` - Filesystem snapshot daemon
- CA certificates for HTTPS connections

The image is built using Nix's `dockerTools.buildImage`, which produces minimal, reproducible images.

## Exposed Ports

- `3000/tcp` - WebUI HTTP server (default)

## Environment Variables

- `RUST_LOG` - Log level (error, warn, info, debug, trace). Default: `info`
- `SSL_CERT_FILE` - CA bundle location (pre-configured)

## Building Locally

To build the Docker image locally using Nix:

```bash
# Build the image
just build-docker

# Load into Docker
docker load < result-docker

# Verify
docker run --rm ghcr.io/agent-harbor/agent-harbor:latest --version
```

## Verification

Run the verification script to test the Docker image:

```bash
# Test a local tarball
./scripts/verify-docker.sh result-docker

# Test the published image
./scripts/verify-docker.sh ghcr.io/blocksense-network/agent-harbor:latest
```
