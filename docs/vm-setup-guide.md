# VM Setup Guide for Fleet Testing

This guide explains how to manually set up existing VMs for use with the Agent Harbor fleet orchestrator. It covers SSH access configuration, Nix installation, and follower enrollment.

## Overview

The fleet orchestrator requires VMs that can:

1. Accept SSH connections from the orchestrator host
2. Run Nix for reproducible builds
3. Communicate with the fleet controller (optional, for advanced scenarios)

## Supported Operating Systems

- Linux (Ubuntu 22.04+, Debian 12+, NixOS)
- macOS (13.0 Ventura+)
- Windows (11, with WSL2 for Nix)

## Prerequisites

Before starting, ensure you have:

- SSH access to your VMs (password or key-based)
- Administrative/sudo access on each VM
- Network connectivity between the orchestrator host and all VMs
- At least 10GB free disk space on each VM (for Nix store)

## Step 1: SSH Access Configuration

### 1.1 Generate SSH Key (if needed)

On your orchestrator host, generate an SSH key if you don't have one:

```bash
ssh-keygen -t ed25519 -C "fleet-orchestrator"
```

### 1.2 Copy SSH Key to VMs

For each VM, copy your public key:

```bash
# Linux/macOS VMs
ssh-copy-id -i ~/.ssh/id_ed25519.pub user@vm-hostname

# Windows VMs (via PowerShell on the VM)
# First, SSH in with password, then:
mkdir -p ~/.ssh
echo "YOUR_PUBLIC_KEY_HERE" >> ~/.ssh/authorized_keys
```

### 1.3 Verify SSH Access

Test passwordless SSH to each VM:

```bash
ssh user@linux-vm "echo 'SSH working on Linux'"
ssh user@macos-vm "echo 'SSH working on macOS'"
ssh user@windows-vm "echo 'SSH working on Windows'"
```

### 1.4 Configure SSH Agent

Add your key to the SSH agent:

```bash
eval "$(ssh-agent -s)"
ssh-add ~/.ssh/id_ed25519
```

For persistent agent configuration, add to your `~/.bashrc` or `~/.zshrc`:

```bash
if [ -z "$SSH_AUTH_SOCK" ]; then
    eval "$(ssh-agent -s)"
    ssh-add ~/.ssh/id_ed25519
fi
```

## Step 2: Install Nix on VMs

### 2.1 Linux VMs

Install Nix using the Determinate Systems installer (recommended):

```bash
ssh user@linux-vm
curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
```

Or use the official Nix installer:

```bash
sh <(curl -L https://nixos.org/nix/install) --daemon
```

After installation, log out and back in, then verify:

```bash
nix --version
```

### 2.2 macOS VMs

Install Nix on macOS:

```bash
ssh user@macos-vm
curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
```

Note: macOS may require additional steps:

- Allow Full Disk Access for Terminal in System Settings > Privacy & Security
- Restart after installation

Verify:

```bash
nix --version
```

### 2.3 Windows VMs (via WSL2)

Windows support requires WSL2 with a Linux distribution:

1. **Enable WSL2** (in Administrator PowerShell):

```powershell
wsl --install -d Ubuntu
```

2. **Install Nix in WSL**:

```bash
wsl
curl --proto '=https' --tlsv1.2 -sSf -L https://install.determinate.systems/nix | sh -s -- install
```

3. **Configure SSH to use WSL** by creating a wrapper script on the Windows side.

## Step 3: Create Workspace Directory

Create a consistent workspace directory on each VM:

```bash
# Linux/macOS
ssh user@vm-hostname "mkdir -p ~/workspace"

# Windows (WSL)
ssh user@windows-vm "wsl -e mkdir -p ~/workspace"
```

## Step 4: Verify Nix Configuration

### 4.1 Enable Flakes (if not using Determinate installer)

Add to `/etc/nix/nix.conf` or `~/.config/nix/nix.conf`:

```
experimental-features = nix-command flakes
```

### 4.2 Test Nix Build

Verify Nix can build packages:

```bash
ssh user@linux-vm "nix build nixpkgs#hello && ./result/bin/hello"
```

## Step 5: Configure Fleet Settings

Create a fleet configuration file on your orchestrator host. See `examples/fleet-cross-platform.toml` for a complete example.

### 5.1 Minimal Configuration

```toml
[fleet]
name = "my-fleet"
concurrency = 3
connect-timeout-secs = 30

[[vms]]
name = "linux-vm"
hostname = "192.168.1.100"
username = "user"
os = "linux"
workspace = "~/workspace"

[[vms]]
name = "macos-vm"
hostname = "192.168.1.101"
username = "user"
os = "macos"
workspace = "~/workspace"
```

### 5.2 Test Configuration

Verify the orchestrator can connect to all VMs:

```bash
ah-fleet-orchestrator verify --config my-fleet.toml
```

## Step 6: Follower Enrollment (Advanced)

For advanced scenarios requiring bidirectional communication, enroll VMs as fleet followers.

Enrollment follows [Executor Enrollment § 2.3](../specs/Executor-Enrollment.md#23-data-driven-enrollment-management--ah-login):
the VM proves its identity with a SPIFFE SVID and connects outbound over mutual TLS.
There is no plaintext or key-trust enrollment path.

### 6.1 Mint a bootstrap token

On a machine with the server in its catalog, mint a single-use token for the VM:

```bash
ah executors mint-token --server <name> --executor-id linux-vm
```

It prints the token, the fleet URL and a ready-to-paste `ah login` line. The token
expires after 10 minutes by default.

### 6.2 Enroll the VM

On the VM:

```bash
ah login service enable
ah login --server <server-url> --fleet-url <fleet-url> \
  --bootstrap-token <token> --identity-provider spiffe
```

The enrollment daemon redeems the token once and connects with the SVID it receives.

## Troubleshooting

### SSH Connection Issues

**Problem**: SSH connection times out

**Solution**:

1. Verify network connectivity: `ping vm-hostname`
2. Check SSH service is running on VM: `sudo systemctl status sshd`
3. Verify firewall allows port 22
4. Check SSH key is in `~/.ssh/authorized_keys`

**Problem**: "Permission denied (publickey)"

**Solution**:

1. Verify key is in SSH agent: `ssh-add -l`
2. Check key permissions: `chmod 600 ~/.ssh/id_ed25519`
3. Verify authorized_keys permissions: `chmod 600 ~/.ssh/authorized_keys`

### Nix Installation Issues

**Problem**: Nix command not found after installation

**Solution**:

1. Log out and log back in
2. Source the Nix profile: `. /nix/var/nix/profiles/default/etc/profile.d/nix-daemon.sh`
3. Verify Nix is in PATH: `which nix`

**Problem**: "error: the sandbox is enabled but we could not get a chroot"

**Solution** (Linux only):

1. Ensure unprivileged user namespaces are enabled:

```bash
sudo sysctl kernel.unprivileged_userns_clone=1
```

### macOS-Specific Issues

**Problem**: Nix installation fails on macOS

**Solution**:

1. Ensure you're using a supported macOS version (13.0+)
2. Grant Full Disk Access to Terminal
3. Disable SIP temporarily if required (not recommended for production)

**Problem**: "Operation not permitted" errors

**Solution**:

1. Restart the Mac after Nix installation
2. Ensure Terminal has Full Disk Access
3. Run `diskutil apfs updatePreboot /` to update preboot volume

### Windows-Specific Issues

**Problem**: WSL2 not available

**Solution**:

1. Enable virtualization in BIOS
2. Run `wsl --install` as Administrator
3. Restart Windows
4. Run `wsl --update` to ensure latest version

**Problem**: SSH to Windows VM fails

**Solution**:

1. Install OpenSSH Server: `Add-WindowsCapability -Online -Name OpenSSH.Server`
2. Start the SSH service: `Start-Service sshd`
3. Set to auto-start: `Set-Service -Name sshd -StartupType 'Automatic'`

## Next Steps

After setting up your VMs:

1. Review the [Fleet Orchestrator Guide](fleet-orchestrator-guide.md) for usage instructions
2. Test with the example configurations in `examples/`
3. Run E2E tests: `AH_FLEET_E2E_TESTS=1 cargo test -p fleet-vm-e2e`

## References

- [Nix Installation Guide](https://nixos.org/download.html)
- [Determinate Systems Nix Installer](https://github.com/DeterminateSystems/nix-installer)
- [SSH Key Management](https://man.openbsd.org/ssh_config.5)
- [WSL2 Documentation](https://docs.microsoft.com/en-us/windows/wsl/)
