# AH CLI: Executor Management

[← Back to CLI Overview](README.md)

---

### 12) Executor Management (`ah executor ...`)

Commands for provisioning and managing remote executor machines. The primary subcommand is `ah executor provision`, which installs Agent Harbor on a remote machine via SSH or WinRM and optionally enrolls it as an executor.

#### ah executor provision

```text
ah executor provision [OPTIONS]

DESCRIPTION
  Provision a remote machine with Agent Harbor by connecting via SSH (or WinRM
  for Windows targets), detecting the remote operating system, installing AH
  using the appropriate platform-specific method, and optionally enrolling the
  machine as an executor with an access point.

  The provisioning workflow:
  1. Connect to the remote machine via SSH or WinRM
  2. Detect the remote OS (Linux distro/version, macOS, or Windows)
  3. Install Agent Harbor using the platform-appropriate method
  4. Optionally set up ZFS or Btrfs for snapshot support
  5. Optionally enroll the machine as an executor
  6. Verify the installation with `ah health --self-check`

OPTIONS
  --host <USER@HOST>          Remote host in user@host or host format (required).
                              When no user is specified, the current username is used.
  --port <PORT>               SSH port number (default: 22). Ignored with --winrm.
  --identity-file <PATH>      Path to the SSH private key file.
  --winrm                     Use WinRM instead of SSH for Windows targets.
  --setup-zfs                 Set up ZFS on the remote machine for snapshot support.
                              Supported on Linux and macOS. Conflicts with --setup-btrfs.
  --setup-btrfs               Set up Btrfs on the remote machine for snapshot support.
                              Only supported on Linux. Conflicts with --setup-zfs.
  --enroll                    Enroll the machine as an executor after provisioning.
                              Requires --access-point.
  --access-point <URL>        Access point URL for executor enrollment.
                              Required when --enroll is specified.
  --skip-verify               Skip the post-installation `ah health --self-check` step.
```

SUPPORTED PLATFORMS:

- **Linux**: Debian/Ubuntu (apt), Fedora/RHEL (dnf/yum), SUSE (zypper), Arch (pacman), or generic `curl | sh`
- **macOS**: `curl | sh` installer
- **Windows (SSH)**: `winget install` with PowerShell fallback
- **Windows (WinRM)**: Same installation methods via WinRM transport

TRANSPORT DETAILS:

- **SSH**: Uses the system `ssh` and `scp` commands, inheriting the user's SSH agent, key chain, and `~/.ssh/config` settings. Supports all platforms including Windows with OpenSSH.
- **WinRM**: Uses `winrs` on Windows hosts or PowerShell `Invoke-Command` for cross-platform WinRM access. Requires WinRM to be enabled on the target.

EXAMPLES:

```bash
# Provision a Linux machine via SSH
ah executor provision --host user@192.168.1.100

# Provision with custom SSH port and identity file
ah executor provision --host user@server.example.com --port 2222 --identity-file ~/.ssh/id_ed25519

# Provision a Windows machine via WinRM
ah executor provision --host admin@windows-host --winrm

# Provision with ZFS snapshot support
ah executor provision --host user@host --setup-zfs

# Provision, set up Btrfs, and enroll as executor
ah executor provision --host user@host --setup-btrfs --enroll --access-point https://ap.example.com

# Provision without post-install verification
ah executor provision --host user@host --skip-verify
```



---
[← Back to CLI Overview](README.md)
