# Reference Devcontainer Configuration

<!-- Copyright 2025 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

This directory contains a reference `devcontainer.json` for a development
container that starts from an Agent Harbor devcontainer base image.

## What This Provides

The reference devcontainer:

- Starts from the Family B base image
  (`ghcr.io/agent-harbor/agent-harbor-ubuntu-devcontainer-base`), which ships
  `ah`, the `agent` and `ah-enroll` accounts, the execution-environment marker
  and the entrypoint that runs the AgentHarborFS branch provider as `agent`
  from container start, so `ah branch` works in every container
- Keeps that entrypoint as PID 1 (`"overrideCommand": false`) and runs as
  `agent`
- Requests no capability, device or relaxed confinement, and needs no
  lifecycle command
- Forwards the REST access point on port 9080
- Configures volume mounts for caches and credentials

A project that brings its own image must meet the same requirements itself;
see `specs/Nix-Devcontainer/Devcontainer-Design.md` § Requirements on a
devcontainer definition.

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
source=ah-cache,target=/home/agent/.cache/agent-harbor,type=volume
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
source=${localEnv:HOME}/.config/agent-harbor,target=/home/agent/.config/agent-harbor,type=bind,consistency=cached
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

## Customizing the Image

To add project tools, build `FROM` the base image instead of naming it:

```jsonc
{
  "build": { "dockerfile": "Dockerfile", "context": "." },
  // Dockerfile: FROM ghcr.io/agent-harbor/agent-harbor-ubuntu-devcontainer-base:latest
  "remoteUser": "agent",
  "overrideCommand": false,
  // ... mounts and ports as in the reference
}
```

The derived image inherits the entrypoint, the accounts and the branch
provider. Do not override `ENTRYPOINT`, and do not install Agent Harbor from
a `postCreateCommand`: Agent Harbor's own launcher never runs lifecycle
commands.

## Port Forwarding

The REST access point listens on port **9080** inside the container. This port
is forwarded to the host automatically via the `forwardPorts` configuration.
The `portsAttributes` section configures VS Code to forward it silently (no
notification popup).

If you need to change the port, update both the `forwardPorts` array and the
`portsAttributes` object. The AH access point port can be configured via
environment variable or configuration file inside the container.
