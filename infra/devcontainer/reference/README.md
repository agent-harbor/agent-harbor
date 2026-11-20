# Reference Devcontainer Configuration

<!-- Copyright 2025 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

This directory contains a reference `devcontainer.json` that demonstrates how to
set up a development container with Agent Harbor installed via the standard
installation script.

## What This Provides

The reference devcontainer:

- Uses the Microsoft base Ubuntu image (`mcr.microsoft.com/devcontainers/base:ubuntu`)
- Installs Agent Harbor automatically via `postCreateCommand`
- Forwards the REST access point on port 9080
- Configures volume mounts for caches and credentials
- Runs as the non-root `vscode` user

## Quick Start

Copy `devcontainer.json` into your project's `.devcontainer/` directory:

```bash
mkdir -p .devcontainer
cp devcontainer.json .devcontainer/devcontainer.json
```

Then open the project in VS Code and select **Reopen in Container**, or use the
[devcontainer CLI](https://github.com/devcontainers/cli):

```bash
devcontainer up --workspace-folder .
```

## Volume Mounts for Caches

The configuration defines two mounts to persist data across container rebuilds:

### Snapshot and Build Cache (Named Volume)

```
source=ah-cache,target=/home/vscode/.cache/agent-harbor,type=volume
```

This named Docker/Podman volume stores:

- Filesystem snapshots
- Build artifacts and intermediate caches
- Downloaded dependencies

The volume is managed by the container runtime and survives container rebuilds.
To inspect or remove it:

```bash
docker volume inspect ah-cache
docker volume rm ah-cache        # to start fresh
```

### Configuration Directory (Bind Mount)

```
source=${localEnv:HOME}/.config/agent-harbor,target=/home/vscode/.config/agent-harbor,type=bind,consistency=cached
```

This bind mount shares the host's AH configuration directory with the container.
It is the primary mechanism for credential propagation (see below).

**Important:** The host directory must exist before starting the container:

```bash
mkdir -p ~/.config/agent-harbor
```

## Credential Propagation

Credentials are propagated into the devcontainer at runtime -- they are never
baked into the container image. There are two supported approaches:

### Option 1: Bind Mount (Recommended)

The reference configuration bind-mounts `~/.config/agent-harbor` from the host
into the container. Place your credentials in this directory on the host:

```bash
# Example: configure an API key on the host
ah config set api-key YOUR_KEY_HERE
```

The container will see the same configuration files immediately.

### Option 2: Environment Variables

For CI/CD or ephemeral environments, pass credentials via environment variables.
Add them to the `containerEnv` section of `devcontainer.json`:

```jsonc
"containerEnv": {
    "AH_LOG_LEVEL": "info",
    "AH_API_KEY": "${localEnv:AH_API_KEY}",
    "AH_AUTH_TOKEN": "${localEnv:AH_AUTH_TOKEN}"
}
```

The `${localEnv:VAR}` syntax forwards host environment variables into the
container. See the [devcontainer variable reference](https://containers.dev/implementors/json_reference/#variables-in-devcontainerjson)
for details.

### Option 3: Docker Secrets or Vault Integration

For production-grade credential management, consider using Docker secrets or
integrating with a secrets manager (HashiCorp Vault, AWS Secrets Manager, etc.)
via a custom `postCreateCommand` script. This approach avoids storing secrets
on the host filesystem entirely.

## Verifying the Installation

After the container starts, verify that Agent Harbor is installed and healthy:

```bash
# Check that the ah binary is available and on PATH
ah --version

# Run the self-check to verify all components are functional:
# - CLI tools are installed and accessible
# - REST access point is reachable on port 9080
# - Configuration is valid
# - FUSE filesystem (if installed) is operational
ah health --self-check
```

The `ah health --self-check` command performs a comprehensive validation of the
AH installation, including verifying that the REST access point is listening and
that the agent can communicate with it.

## Customizing the Base Image

The reference uses `mcr.microsoft.com/devcontainers/base:ubuntu`, but any base
image works. The install script supports:

- **Debian/Ubuntu** (APT-based): `ubuntu:24.04`, `debian:bookworm`, etc.
- **Fedora/RHEL** (DNF/YUM-based): `fedora:40`, `rockylinux:9`, etc.
- **Alpine** (APK-based, experimental): `alpine:3.20`

To use a different base image, change the `image` field:

```jsonc
{
  "image": "mcr.microsoft.com/devcontainers/base:alpine",
  "postCreateCommand": "curl -fsSL https://install.agent-harbor.com | sh",
  // ... rest of configuration
}
```

Alternatively, use a `build` section with a custom Dockerfile:

```jsonc
{
  "build": {
    "dockerfile": "Dockerfile",
    "context": ".",
  },
  "postCreateCommand": "curl -fsSL https://install.agent-harbor.com | sh",
  // ... rest of configuration
}
```

## Port Forwarding

The REST access point listens on port **9080** inside the container. This port
is forwarded to the host automatically via the `forwardPorts` configuration.
The `portsAttributes` section configures VS Code to forward it silently (no
notification popup).

If you need to change the port, update both the `forwardPorts` array and the
`portsAttributes` object. The AH access point port can be configured via
environment variable or configuration file inside the container.

## Installation Options

The default `postCreateCommand` installs the full Agent Harbor suite. To
customize, pass options to the install script:

```jsonc
// No prompts (what a container needs)
"postCreateCommand": "curl -fsSL https://install.agent-harbor.com | sh -s -- --yes"

// The CLI without the desktop app
"postCreateCommand": "curl -fsSL https://install.agent-harbor.com | sh -s -- --variant agent-harbor-cli --yes"

// The AgentHarborFS filesystem only
"postCreateCommand": "curl -fsSL https://install.agent-harbor.com | sh -s -- --variant agent-harbor-fs --yes"
```

`curl -fsSL https://install.agent-harbor.com | sh -s -- --help` lists all options.
