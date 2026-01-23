# Garage Object Storage Deployment Guide for CI Test Sharding

## Overview

This guide documents the deployment of Garage S3-compatible object storage on solunska-server for CI test archive distribution. Garage serves as the local S3-compatible cache, eliminating network latency to external services like Cloudflare R2.

## Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                     GitHub Actions CI                        │
│                                                              │
│  ┌──────────────┐                                           │
│  │ build-and-   │  1. Create nextest archive                │
│  │ archive job  │  2. Upload to Garage S3                   │
│  └──────┬───────┘                                           │
│         │                                                    │
│         ▼                                                    │
│  ┌─────────────────────────────────────────────┐           │
│  │         Local Garage S3 Storage              │           │
│  │     (solunska-server:3900)                   │           │
│  │                                               │           │
│  │  s3://agent-harbor-ci-test-archives/         │           │
│  │    └── tests-{run_id}-{attempt}.tar.zst     │           │
│  └─────────────────────────────────────────────┘           │
│         │          │          │                             │
│         ▼          ▼          ▼         (8 shards)          │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐                    │
│  │ Shard 1  │ │ Shard 2  │ │ Shard 8  │                    │
│  │ Download │ │ Download │ │ Download │                    │
│  │ & Test   │ │ & Test   │ │ & Test   │                    │
│  └──────────┘ └──────────┘ └──────────┘                    │
│                                                              │
│  ┌──────────────┐                                           │
│  │ cleanup-     │  Delete archives older than 7 days        │
│  │ archives job │                                           │
│  └──────────────┘                                           │
└─────────────────────────────────────────────────────────────┘
```

## Requirements

### Hardware

- **CPU**: Minimal requirements (Garage is efficient)
- **Memory**: 1-2 GB RAM
- **Storage**: SSD or NVMe for data and metadata
  - Estimate: ~50 GB for CI archives with 7-day retention
  - Archive size: ~100-500 MB per build
  - Workflow runs: Multiple times per day
- **Network**: Low-latency connection to CI runners (same datacenter)

### Software

- Docker or Podman for containerized deployment
- OR standalone binary deployment (single Rust binary)

## Deployment Configuration

### Single-Node Docker Deployment

Create a directory structure:

```bash
mkdir -p /opt/garage/{config,data,metadata}
```

Create configuration file `/opt/garage/config/garage.toml`:

```toml
# Garage configuration for CI test archive storage
metadata_dir = "/var/lib/garage/meta"
data_dir = "/var/lib/garage/data"

# Database engine (choose one):
# - lmdb: stable, recommended for single-node
# - sqlite: alternative, good performance
db_engine = "lmdb"

# Replication mode: "1" for single-node (no redundancy needed for CI cache)
replication_mode = "1"

# Compression for efficiency
compression_level = 1

# RPC bind address (internal communication, not needed for single-node)
rpc_bind_addr = "[::]:3901"

# RPC public address (how nodes find each other)
rpc_public_addr = "127.0.0.1:3901"

# Bootstrap peers (none for single-node)
bootstrap_peers = []

[s3_api]
# S3 API endpoint
api_bind_addr = "[::]:3900"
s3_region = "garage"
root_domain = ".s3.garage.localhost"

[s3_web]
# Optional: Web interface bind address
bind_addr = "[::]:3902"
root_domain = ".web.garage.localhost"

[k2v_api]
# Optional: K2V API (not needed for CI use case)
# api_bind_addr = "[::]:3904"

[admin]
# Admin API for management
api_bind_addr = "[::]:3903"
# Optional: secure with bearer token
# admin_token = "your-secret-admin-token-here"

# Metrics endpoint for Prometheus
metrics_token = "your-metrics-token-here"
```

### Docker Compose Deployment

Create `/opt/garage/docker-compose.yml`:

```yaml
version: '3.8'

services:
  garage:
    image: dxflrs/garage:v1.0.0
    container_name: garage-ci-cache
    restart: unless-stopped

    # Network configuration
    network_mode: host

    # Volume mounts
    volumes:
      - /opt/garage/config:/etc/garage:ro
      - /opt/garage/data:/var/lib/garage/data
      - /opt/garage/metadata:/var/lib/garage/meta

    # Resource limits (adjust based on load)
    deploy:
      resources:
        limits:
          memory: 2G
        reservations:
          memory: 1G

    # Health check
    healthcheck:
      test: ['CMD', 'curl', '-f', 'http://localhost:3900/health']
      interval: 30s
      timeout: 10s
      retries: 3
      start_period: 40s

    # Environment variables (if needed)
    environment:
      RUST_LOG: garage=info
```

### Initial Setup

1. Start Garage:

```bash
cd /opt/garage
docker-compose up -d
```

2. Get Garage node ID:

```bash
docker exec garage-ci-cache garage node id
```

3. Configure the cluster layout (single-node):

```bash
# Assign 1.0 capacity (TB) to this node in zone 'dc1'
docker exec garage-ci-cache garage layout assign \
  -z dc1 -c 1.0 $(docker exec garage-ci-cache garage node id)

# Apply the layout
docker exec garage-ci-cache garage layout apply --version 1
```

4. Create a bucket for CI test archives:

```bash
docker exec garage-ci-cache garage bucket create agent-harbor-ci-test-archives
```

5. Create access credentials:

```bash
docker exec garage-ci-cache garage key create ci-test-archive-key

# Output will show:
# Key ID: GK...
# Secret key: ...
```

6. Allow the key to access the bucket:

```bash
docker exec garage-ci-cache garage bucket allow \
  --read --write --owner \
  agent-harbor-ci-test-archives \
  --key ci-test-archive-key
```

## Network Access Configuration

### Firewall Rules

Garage needs to be accessible from CI runners on port 3900 (S3 API):

```bash
# Example firewall configuration (adjust for your setup)
# Allow port 3900 from CI runner network
iptables -A INPUT -p tcp --dport 3900 -s <CI_RUNNER_NETWORK> -j ACCEPT

# Optional: Port 3903 for admin API (restrict to management network)
iptables -A INPUT -p tcp --dport 3903 -s <MANAGEMENT_NETWORK> -j ACCEPT
```

### DNS or IP Configuration

CI runners need to connect to Garage via:

- **Option 1**: Direct IP address + port (e.g., `http://10.x.x.x:3900`)
- **Option 2**: DNS name (e.g., `http://garage.internal.domain:3900`)

Update GitHub secrets for Garage endpoint:

When migrating from R2 to Garage, you would update the CLOUDFLARE_ACCOUNT_ID
to construct a different endpoint URL, or modify the CI workflow to use a
dedicated GARAGE_ENDPOINT_URL secret.

For M1 testing with Garage alongside R2:

```bash
# Option: Add a separate Garage endpoint secret
# GARAGE_ENDPOINT_URL=http://garage.internal.domain:3900
# Then update CI workflow to prefer Garage when available
```

## Retention Policy Setup

Garage doesn't have built-in lifecycle policies like AWS S3, so we implement retention via the CI cleanup job (already implemented in `.github/workflows/ci.yml`).

The cleanup job runs after tests complete and deletes archives older than 7 days using the `AWS_ENDPOINT_URL` environment variable (set from `AGENT_HARBOR_CI_ARTIFACTS_S3_URL` secret).

## Health Checks and Monitoring

### Prometheus Metrics

Garage exposes Prometheus metrics at `http://localhost:3903/metrics` (protected by bearer token).

Add to your Prometheus configuration:

```yaml
scrape_configs:
  - job_name: 'garage'
    static_configs:
      - targets: ['garage.internal.domain:3903']
    bearer_token: 'your-metrics-token-here'
```

### Key Metrics to Monitor

- `garage_api_request_counter` - Request count by method and status
- `garage_api_request_duration_seconds` - Request latency percentiles
- `garage_block_bytes_read` - Data read throughput
- `garage_block_bytes_written` - Data write throughput
- `garage_block_queue_length` - Background task queue depth
- `garage_replication_factor` - Should be 1 for single-node

### Grafana Dashboard

Import the official Garage Grafana dashboard:

- Dashboard ID: Available at <https://garagehq.deuxfleurs.fr/documentation/cookbook/monitoring/>

### Simple Health Check Script

```bash
#!/bin/bash
# /usr/local/bin/garage-health-check.sh

ENDPOINT="http://localhost:3900"
BUCKET="agent-harbor-ci-test-archives"

# Test S3 API connectivity
if aws s3 ls "s3://${BUCKET}/" --endpoint-url "$ENDPOINT" >/dev/null 2>&1; then
  echo "OK: Garage S3 API is accessible"
  exit 0
else
  echo "ERROR: Cannot access Garage S3 API"
  exit 1
fi
```

Add to cron for periodic checks:

```cron
*/5 * * * * /usr/local/bin/garage-health-check.sh || mail -s "Garage Health Check Failed" ops@example.com
```

## Backup Strategy

For CI test archives, backups are **not critical** because:

- Archives are ephemeral (7-day retention)
- Archives can be rebuilt from source code at any time
- Loss of cache only impacts CI speed, not correctness

However, if you want to backup Garage configuration and metadata:

```bash
# Backup configuration
cp -r /opt/garage/config /backup/garage-config-$(date +%Y%m%d)

# Backup metadata (LMDB database)
docker exec garage-ci-cache garage repair scrub start
docker exec garage-ci-cache garage repair scrub wait
tar czf /backup/garage-metadata-$(date +%Y%m%d).tar.gz /opt/garage/metadata
```

## Testing the Deployment

### Manual Upload/Download Test

```bash
# Set environment variables
export AWS_ENDPOINT_URL="http://garage.internal.domain:3900"
export AWS_ACCESS_KEY_ID="GK..."
export AWS_SECRET_ACCESS_KEY="..."
export AWS_REGION="garage"

# Create a test file
echo "test content" > test.txt

# Upload
aws s3 cp test.txt s3://agent-harbor-ci-test-archives/test.txt

# Download
aws s3 cp s3://agent-harbor-ci-test-archives/test.txt downloaded-test.txt

# Verify
diff test.txt downloaded-test.txt

# Cleanup
aws s3 rm s3://agent-harbor-ci-test-archives/test.txt
```

### Nextest Archive Test

```bash
# Build nextest archive
cargo nextest archive --workspace --archive-file tests.tar.zst

# Upload to Garage
aws s3 cp tests.tar.zst s3://agent-harbor-ci-test-archives/test-archive.tar.zst \
  --endpoint-url "$AWS_ENDPOINT_URL"

# Download on another machine (simulating CI runner)
aws s3 cp s3://agent-harbor-ci-test-archives/test-archive.tar.zst downloaded.tar.zst \
  --endpoint-url "$AWS_ENDPOINT_URL"

# Run tests from archive
cargo nextest run --archive-file downloaded.tar.zst --partition hash:1/8
```

## Troubleshooting

### Connection Issues

```bash
# Check Garage is running
docker ps | grep garage

# Check logs
docker logs garage-ci-cache

# Check network connectivity from CI runner
curl http://garage.internal.domain:3900/

# Check S3 API endpoint
aws s3 ls --endpoint-url "http://garage.internal.domain:3900"
```

### Performance Issues

```bash
# Check Garage metrics
curl http://localhost:3903/metrics -H "Authorization: Bearer your-metrics-token-here"

# Check disk I/O
iostat -x 1

# Check memory usage
docker stats garage-ci-cache
```

### Storage Space Issues

```bash
# Check disk usage
du -sh /opt/garage/data

# List all archives
aws s3 ls s3://agent-harbor-ci-test-archives/ --endpoint-url "$AWS_ENDPOINT_URL"

# Manually trigger cleanup (run cleanup logic from CI workflow)
```

## Security Considerations

1. **Access Keys**: Store access keys securely in GitHub Secrets
2. **Network**: Restrict Garage ports to CI runner network only
3. **Admin API**: Protect admin API with bearer token and restrict network access
4. **Metrics**: Protect metrics endpoint with bearer token
5. **HTTPS**: Consider adding TLS termination (nginx/traefik) for production

## References

- [Garage Official Documentation](https://garagehq.deuxfleurs.fr/documentation/)
- [Garage Quick Start Guide](https://garagehq.deuxfleurs.fr/documentation/quick-start/)
- [Garage S3 Compatibility](https://garagehq.deuxfleurs.fr/documentation/reference-manual/s3-compatibility/)
- [Cargo Nextest Archiving](https://nexte.st/docs/ci-features/archiving/)
- [CI Workflow Configuration](../../.github/workflows/ci.yml)
