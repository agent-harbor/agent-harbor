# Devcontainer Platform Quirks

Known platform-specific behaviors, workarounds, and caveats for running
Agent Harbor devcontainers on macOS, Windows, and Linux.

## macOS

### Docker Desktop Socket Location

Docker Desktop on macOS exposes the Docker socket at different paths
depending on the version and installation method:

| Path                        | Docker Desktop Version                     |
| --------------------------- | ------------------------------------------ |
| `/var/run/docker.sock`      | Classic (symlink, may require permissions) |
| `~/.docker/run/docker.sock` | Docker Desktop 4.13+ (user-scoped)         |

Agent Harbor's `DevcontainerManager` relies on the Docker CLI which
handles socket discovery automatically. No manual socket path
configuration is required.

**Alternative runtimes**: [Colima](https://github.com/abiosoft/colima)
and [OrbStack](https://orbstack.dev/) provide Docker-compatible sockets
at different paths. Both are tested and functional with Agent Harbor.

### File Sharing Backend

Docker Desktop for macOS supports two file sharing implementations for
bind mounts between the host and containers:

| Backend       | Default Since      | Characteristics                                               |
| ------------- | ------------------ | ------------------------------------------------------------- |
| **VirtioFS**  | Docker Desktop 4.x | Better inode consistency, native macOS FS events, recommended |
| **gRPC-FUSE** | Docker Desktop 2.x | Older, may have stale inode metadata, slower for large trees  |

To check or change the backend: Docker Desktop > Settings > General >
"Choose file sharing implementation for your containers".

**Impact on Agent Harbor**: The AgentHarborFS FUSE layer inside containers is
unaffected (it operates on the container's own filesystem). However,
workspace bind mounts from the host may exhibit slightly different
`stat()` behavior between the two backends, particularly for
`st_nlink` and `st_ino` values.

### Case-Insensitive Host Filesystem

macOS default filesystem (APFS) is case-insensitive (but
case-preserving). The container filesystem (overlay/ext4) is
case-sensitive. This can cause confusing behavior when:

- A file named `README.md` on the host is accessed as `readme.md`
  (succeeds on macOS, fails on Linux).
- Git repositories with case-only renames may not work correctly through
  bind mounts.

**Recommendation**: Avoid relying on case-sensitive file names in
bind-mounted directories. The workspace inside the container uses the
container's filesystem, so case sensitivity is only an issue for
explicitly bind-mounted host directories.

### Docker Desktop Resource Limits

Docker Desktop on macOS runs containers inside a lightweight Linux VM.
The VM's resource limits are configured in Docker Desktop settings:

- **Memory**: Default 2 GB (may be insufficient for large builds)
- **CPU**: Default 50% of host cores
- **Disk**: Default 64 GB virtual disk

These limits apply to _all_ running containers combined, not per
container. Agent Harbor's `ResourceLimits` in `ContainerConfig` set
per-container limits within the VM's overall budget.

## Windows

### WSL2 Backend Requirement

Docker Desktop on Windows requires the WSL2 backend to run Linux
containers. The legacy Hyper-V backend is deprecated and not tested with
Agent Harbor.

To verify WSL2 is active:

```powershell
wsl --status
docker info | findstr "Server Version"
```

If the WSL2 backend is not enabled: Docker Desktop > Settings >
General > "Use the WSL 2 based engine".

### Path Translation

Windows host paths are translated to WSL2 mount paths when
bind-mounting into containers:

| Windows Path               | WSL2/Container Path          |
| -------------------------- | ---------------------------- |
| `C:\Users\alice\project`   | `/mnt/c/Users/alice/project` |
| `D:\data`                  | `/mnt/d/data`                |
| `\\wsl$\Ubuntu\home\alice` | `/home/alice` (native WSL)   |

Docker Desktop handles this translation automatically for bind mounts
specified through `docker run -v`. Agent Harbor's `DevcontainerManager`
passes paths through the Docker CLI, so no manual translation is needed.

**Caveat**: UNC paths (`\\server\share`) and mapped network drives
(`Z:\`) are not supported for bind mounts.

### Line Ending Handling (CRLF vs LF)

Windows uses CRLF (`\r\n`) line endings by default. Shell scripts and
configuration files inside Linux containers expect LF (`\n`) endings.
CRLF line endings in bind-mounted files will cause:

- Shell scripts to fail with `\r: command not found`
- Git diff noise if `.gitattributes` is not configured
- JSONC parser failures if `\r` appears before comment markers

**Recommendations**:

1. Configure Git on Windows: `git config --global core.autocrlf input`
2. Include a `.gitattributes` file with `* text=auto eol=lf` for
   repository files that will be bind-mounted into containers.
3. Use `.editorconfig` to enforce LF in the project.

### Named Pipe Docker Socket

On Windows, Docker Desktop communicates via a named pipe rather than a
Unix socket:

| Platform    | Docker Socket                         |
| ----------- | ------------------------------------- |
| Linux/macOS | `/var/run/docker.sock` (Unix socket)  |
| Windows     | `\\.\pipe\docker_engine` (named pipe) |

The Docker CLI handles this automatically. Agent Harbor uses the CLI
exclusively, so no socket configuration is needed.

### WSL2 Filesystem Performance

Accessing files on the Windows filesystem (`/mnt/c/...`) from inside
WSL2 is significantly slower than accessing files on the WSL2 native
filesystem (`/home/...`). For best performance:

- Clone repositories inside WSL2's native filesystem
- Use the WSL2 filesystem path for the workspace directory
- Avoid placing large node_modules or cargo target directories on
  `/mnt/c/`

## Linux

### Docker vs Podman

Linux supports both Docker and Podman as container runtimes. Key
differences:

| Feature          | Docker                       | Podman                               |
| ---------------- | ---------------------------- | ------------------------------------ |
| Daemon           | `dockerd` (root or rootless) | Daemonless (fork/exec)               |
| Default network  | `bridge` (docker0)           | CNI/Netavark                         |
| Socket           | `/var/run/docker.sock`       | Per-user `podman.sock`               |
| Rootless default | No (requires setup)          | Yes                                  |
| Compose support  | Native `docker compose`      | `podman-compose` or `podman compose` |

Agent Harbor's `DevcontainerManager` auto-detects the available runtime,
preferring Docker if both are installed.

### Rootless Docker / Podman

Both Docker and Podman support rootless operation on Linux. In rootless
mode:

- The container runtime runs as a regular user (no root daemon).
- User namespace remapping (`/etc/subuid`, `/etc/subgid`) maps host UIDs
  to container UIDs.
- Bind-mounted files appear owned by `nobody` inside the container
  unless UID mapping is configured.
- Privileged operations (e.g., binding to ports below 1024) require
  `net.ipv4.ip_unprivileged_port_start=0` or `sysctl` configuration.

**Impact on Agent Harbor**: The `remoteUser` field in
`devcontainer.json` should match the expected UID inside the container.
The reference devcontainer sets `remoteUser: "vscode"` (UID 1000) which
aligns with the default subuid mapping on most distributions.

To verify rootless mode:

```bash
# Docker
docker info 2>/dev/null | grep -i rootless

# Podman (rootless if not root)
id -u  # non-zero means rootless
```

### Cgroup v2 (Unified Hierarchy)

Modern Linux distributions use cgroup v2 by default:

| Distribution | cgroup Version | Since               |
| ------------ | -------------- | ------------------- |
| Fedora       | v2             | Fedora 31 (2019)    |
| Ubuntu       | v2             | Ubuntu 21.10 (2021) |
| Debian       | v2             | Debian 11 (2021)    |
| RHEL/CentOS  | v2             | RHEL 9 (2022)       |

To check the active cgroup version:

```bash
# v2 if this file exists:
test -f /sys/fs/cgroup/cgroup.controllers && echo "cgroup v2" || echo "cgroup v1"
```

**Impact on Agent Harbor**: Resource limits (`ResourceLimits` in
`ContainerConfig`) work on both v1 and v2, but the kernel interfaces
differ. Docker and Podman abstract this; no Agent Harbor configuration
changes are needed.

### FUSE Inside Containers

Agent Harbor's AgentHarborFS requires FUSE (`/dev/fuse`) inside containers.
This is not available by default and requires explicit configuration:

```json
{
  "runArgs": ["--device", "/dev/fuse", "--cap-add", "SYS_ADMIN"],
  "securityOpt": ["apparmor:unconfined"]
}
```

Or in Docker CLI form:

```bash
docker run --device /dev/fuse --cap-add SYS_ADMIN ...
```

**Security note**: `--cap-add SYS_ADMIN` grants broad privileges. In
production, prefer `--device /dev/fuse` with a targeted AppArmor or
seccomp profile that allows only FUSE-related syscalls.

The reference devcontainer (`infra/devcontainer/reference/devcontainer.json`)
includes the necessary FUSE configuration.

### SELinux (Fedora, RHEL)

On distributions with SELinux enabled (Fedora, RHEL, CentOS), bind
mounts require the `:z` or `:Z` suffix for correct labeling:

- `:z` (shared) -- allows multiple containers to access the volume
- `:Z` (private) -- restricts access to a single container

Docker and Podman handle this when SELinux is detected. Agent Harbor's
`MountSpec` does not currently include SELinux label options; the
runtimes apply default labeling. If bind-mount permission errors occur on
SELinux-enforcing systems, verify the SELinux context:

```bash
ls -Z /path/to/workspace
# Expected: system_u:object_r:container_file_t:s0
```

### Podman Network Differences

Podman uses Netavark (or CNI on older versions) for container
networking, which behaves differently from Docker's bridge network:

- **DNS resolution**: Podman containers resolve each other by name
  within a pod; Docker containers use an embedded DNS server on the
  bridge network.
- **Port publishing**: Podman uses `slirp4netns` or `pasta` for rootless
  port forwarding, which may have higher latency than Docker's
  `docker-proxy`.
- **Network creation**: `podman network create` uses Netavark; subnet
  allocation differs from Docker.

Agent Harbor's `NetworkSpec` uses the "bridge" network name, which both
Docker and Podman understand (Podman maps it to its default network).
