# VM Provisioning via Standard Install

This document describes how to provision any virtual machine for Agent Harbor
using the standard installation script. No pre-built images or special
cloud-config templates are required -- any Linux distribution supported by
the install script works out of the box.

## Overview

The provisioning workflow is:

1. Create a VM with any supported Linux distribution.
2. Run the standard install script: `curl -fsSL https://install.agent-harbor.com | sh`
3. Verify with `ah health --self-test`.

That is it. The install script handles repository configuration, package
installation, and initial setup for Debian/Ubuntu (APT), Fedora/RHEL/CentOS
(DNF/YUM), and Alpine Linux (APK).

## Provisioning Methods

### Manual provisioning (SSH)

If you have a running VM accessible via SSH, you can provision it manually:

```bash
# SSH into the VM
ssh user@vm-host

# Run the install script
curl -fsSL https://install.agent-harbor.com | sh

# Verify
ah health --self-test
```

### Automated provisioning (cloud-init)

For automated deployments, use a cloud-init user-data file to provision the
VM on first boot. Sample configs are provided in `infra/vm/cloud-config/`:

- `cloud-config-generic.yaml` -- Works on any Linux distribution
- `cloud-config-ubuntu.yaml` -- Ubuntu-specific with optional ZFS/Btrfs
- `cloud-config-alpine.yaml` -- Alpine-specific with musl considerations

#### Minimal cloud-config example

```yaml
#cloud-config
users:
  - name: ah
    sudo: ALL=(ALL) NOPASSWD:ALL
    shell: /bin/bash
    ssh_authorized_keys:
      - ssh-ed25519 AAAA... your-orchestrator-key

package_update: true

runcmd:
  - curl -fsSL https://install.agent-harbor.com | sh
  - su - ah -c 'ah health --self-test'
```

### Programmatic provisioning (Rust API)

The `ah-vm` crate provides a `provision` module for programmatic provisioning:

```rust
use ah_vm::provision::{ProvisionConfig, provision_vm, generate_cloud_config};

// Generate a cloud-config from Rust code:
let config = ProvisionConfig {
    ssh_public_key: Some("ssh-ed25519 AAAA... key".to_string()),
    run_health_check: true,
    ..ProvisionConfig::default()
};
let yaml = generate_cloud_config(&config);

// Or provision a running VM directly via the orchestrator:
// let result = provision_vm(&orchestrator, &vm_id, &config)?;
```

## SSH Key Setup for Orchestrator Access

The orchestrator (e.g., `ah-fleetctl`) needs SSH access to provisioned VMs.
This section explains how to configure SSH keys.

### Generate an SSH key pair

If you do not already have a dedicated orchestrator key:

```bash
ssh-keygen -t ed25519 -C "ah-orchestrator" -f ~/.ssh/ah_orchestrator_ed25519 -N ""
```

This creates:

- `~/.ssh/ah_orchestrator_ed25519` -- private key (keep on the orchestrator host)
- `~/.ssh/ah_orchestrator_ed25519.pub` -- public key (deploy to VMs)

### Deploy the public key to VMs

**Via cloud-config (recommended):**

Include the public key in the `ssh_authorized_keys` field of the cloud-config:

```yaml
users:
  - name: ah
    ssh_authorized_keys:
      - ssh-ed25519 AAAA... ah-orchestrator
```

**Manually via SSH:**

```bash
ssh user@vm-host "mkdir -p ~/.ssh && chmod 700 ~/.ssh"
cat ~/.ssh/ah_orchestrator_ed25519.pub | ssh user@vm-host "cat >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys"
```

### Key-based authentication only

For security, disable password authentication on provisioned VMs:

```yaml
# In cloud-config:
ssh_pwauth: false
```

Or manually in `/etc/ssh/sshd_config`:

```
PasswordAuthentication no
```

### Where orchestrators store SSH keys

The orchestrator stores SSH private keys in the Agent Harbor configuration
directory:

- Linux: `~/.config/agent-harbor/ssh/`
- macOS: `~/Library/Application Support/agent-harbor/ssh/`

The key path is configurable via the `AH_SSH_KEY_PATH` environment variable
or the `ssh.identity_file` field in the Agent Harbor configuration.

## ZFS Setup for Snapshot Support (Optional)

ZFS provides robust copy-on-write snapshots that Agent Harbor can use for
session state management.

### Ubuntu

Ubuntu ships ZFS kernel modules, so only the userspace tools are needed:

```bash
sudo apt-get install -y zfsutils-linux

# Create a ZFS pool on a dedicated disk (replace /dev/vdb with your disk)
sudo zpool create ahpool /dev/vdb

# Create a dataset for AH sessions
sudo zfs create ahpool/sessions

# Verify
sudo zpool status ahpool
```

### Alpine

```bash
sudo apk add zfs zfs-lts
sudo modprobe zfs

# Create pool and dataset
sudo zpool create ahpool /dev/vdb
sudo zfs create ahpool/sessions
```

### Fedora / RHEL

```bash
sudo dnf install -y zfs
sudo modprobe zfs

sudo zpool create ahpool /dev/vdb
sudo zfs create ahpool/sessions
```

### Configuring AH to use ZFS snapshots

After setting up ZFS, configure Agent Harbor to use it for session snapshots
by setting the snapshot backend in the AH configuration:

```toml
[snapshots]
backend = "zfs"
dataset = "ahpool/sessions"
```

## Btrfs Setup for Snapshot Support (Optional)

Btrfs is another copy-on-write filesystem with snapshot support. It is
available on most Linux distributions by default.

### Ubuntu

```bash
sudo apt-get install -y btrfs-progs

# Format a dedicated disk with Btrfs
sudo mkfs.btrfs /dev/vdb

# Mount it
sudo mkdir -p /mnt/ah-data
sudo mount /dev/vdb /mnt/ah-data

# Create a subvolume for AH sessions
sudo btrfs subvolume create /mnt/ah-data/sessions

# Add to /etc/fstab for persistence
echo "/dev/vdb /mnt/ah-data btrfs defaults 0 0" | sudo tee -a /etc/fstab
```

### Alpine

```bash
sudo apk add btrfs-progs
sudo mkfs.btrfs /dev/vdb
sudo mkdir -p /mnt/ah-data
sudo mount /dev/vdb /mnt/ah-data
sudo btrfs subvolume create /mnt/ah-data/sessions
```

### Configuring AH to use Btrfs snapshots

```toml
[snapshots]
backend = "btrfs"
path = "/mnt/ah-data/sessions"
```

## Verification

After provisioning, verify the installation:

### Quick version check

```bash
ah --version
```

### Comprehensive self-test

```bash
ah health --self-test
```

The self-test validates:

- Agent Harbor binaries are installed and accessible in `$PATH`.
- Configuration files are present and valid.
- Required system dependencies are available.
- Network connectivity to Agent Harbor services.
- Filesystem permissions and capabilities.

### JSON output for automation

```bash
ah health --self-test --json
```

Returns machine-readable JSON that automation tools and orchestrators can
parse to determine provisioning success:

```json
{
  "status": "ok",
  "checks": [
    { "name": "binary_installed", "status": "pass" },
    { "name": "config_valid", "status": "pass" },
    { "name": "network_reachable", "status": "pass" }
  ]
}
```

## Supported Distributions

The install script currently supports:

| Distribution       | Package Manager | Status       |
| ------------------ | --------------- | ------------ |
| Ubuntu 20.04+      | APT             | Supported    |
| Debian 12+         | APT             | Supported    |
| Fedora 38+         | DNF             | Supported    |
| RHEL/CentOS 8+     | DNF/YUM         | Supported    |
| Rocky/AlmaLinux 8+ | DNF/YUM         | Supported    |
| Amazon Linux 2023  | DNF             | Supported    |
| Alpine 3.18+       | APK             | Experimental |
| NixOS              | Nix             | Via flake    |

## Troubleshooting

### Install script fails with "curl: command not found"

Some minimal images do not ship curl. Install it first:

```bash
# Ubuntu/Debian
apt-get update && apt-get install -y curl

# Alpine
apk add curl

# Fedora/RHEL
dnf install -y curl
```

### Health check fails with "command not found"

The `ah` binary may not be in `$PATH` for the current shell session. Either:

- Start a new shell session (`bash -l`).
- Source the profile (`source ~/.profile`).
- Use the full path (`/usr/local/bin/ah health --self-test`).

### Cloud-init did not run

Verify cloud-init is installed and enabled in your VM image:

```bash
cloud-init status
cloud-init query userdata
```

Check cloud-init logs for errors:

```bash
cat /var/log/cloud-init-output.log
```

## References

- [Install script source](../install/) (bundled by [scripts/bundle-install-script.sh](../scripts/bundle-install-script.sh))
- [Cloud-config samples](../infra/vm/cloud-config/)
- [VmOrchestrator trait](../crates/ah-vm/src/orchestrator.rs)
- [Provisioning module](../crates/ah-vm/src/provision.rs)
- [Cloud-init documentation](https://cloudinit.readthedocs.io/en/latest/)
- [ZFS on Linux](https://openzfs.github.io/openzfs-docs/)
- [Btrfs documentation](https://btrfs.readthedocs.io/)
