# VM Platform Quirks

Known platform-specific behaviors, workarounds, and caveats for running
Agent Harbor VM sandboxes on macOS (Lima), Linux (QEMU/KVM), and Windows
(Hyper-V).

## macOS (Lima)

### Virtualization Backend

Lima supports two virtualization backends on macOS:

| Backend                            | Platforms              | Characteristics                                    |
| ---------------------------------- | ---------------------- | -------------------------------------------------- |
| **Apple Virtualization.framework** | Apple Silicon (M1/M2+) | Native macOS hypervisor, best performance, aarch64 |
| **QEMU**                           | Intel + Apple Silicon  | Wider compatibility, slower on Apple Silicon       |

Lima automatically selects the best available backend. On Apple Silicon,
Virtualization.framework is preferred. On Intel Macs, QEMU is the only
option.

To check which backend a Lima VM is using:

```bash
limactl list --json | jq '.vmType'
```

**Impact on Agent Harbor**: Both backends are transparent to the
orchestrator. The guest is always a Linux VM regardless of the host
architecture or backend.

See <https://lima-vm.io/docs/config/vmtype/>

### File Sharing

Lima provides file sharing between the host and guest using one of
these mechanisms:

| Mechanism         | Default On       | Characteristics                                 |
| ----------------- | ---------------- | ----------------------------------------------- |
| **Reverse sshfs** | QEMU backend     | Slower, works everywhere, FUSE-based            |
| **virtiofs**      | VZ backend (M1+) | Fast, native, requires Virtualization.framework |
| **9p**            | Legacy           | Deprecated, limited performance                 |

To check the file sharing method:

```bash
limactl list --json | jq '.mountType'
```

**Impact on Agent Harbor**: File sharing affects bind-mount performance
but does not affect the VM orchestrator's operation. Commands executed
via `limactl shell` and file copies via `limactl copy` work identically
regardless of the sharing mechanism.

See <https://lima-vm.io/docs/config/mount/>

### Port Forwarding

Lima automatically forwards ports from the guest to the host. When a
service listens on a port inside the VM, it becomes accessible on the
same port on localhost (subject to availability). This is handled by
Lima's built-in SSH-based port forwarding.

**Caveat**: If the host port is already in use, Lima silently skips the
forwarding. Check `limactl list --json` for the `sshLocalPort` field
to find the SSH port for a specific VM.

### Default User

The default SSH user for Lima VMs matches the macOS username (retrieved
from `$USER`). This differs from QEMU/KVM and Hyper-V which create a
dedicated `ah` user via cloud-init.

### Cloud-init Support

Lima uses its own provisioning mechanism rather than standard cloud-init
ISOs. The Lima YAML configuration file supports user-data fields that
are translated to cloud-init internally. The orchestrator passes
templates (e.g., "default", "ubuntu") to `limactl create`, which
handles all provisioning automatically.

### Template-based Creation

Unlike QEMU/KVM and Hyper-V which require pre-downloaded disk images,
Lima VMs are created from templates that specify the image URL, VM
configuration, and provisioning. Lima downloads and caches images
automatically.

Well-known templates: `default`, `ubuntu`, `alpine`, `fedora`, `debian`,
`archlinux`.

Custom templates can be specified as local YAML files or URLs.

See <https://lima-vm.io/docs/templates/>

## Linux (QEMU/KVM)

### KVM Hardware Acceleration

QEMU requires KVM (Kernel-based Virtual Machine) for acceptable
performance. Without KVM, QEMU falls back to software emulation which
is 10-100x slower.

**Prerequisites**:

- `/dev/kvm` must exist (kernel module `kvm_intel` or `kvm_amd` loaded)
- The current user must have read/write access to `/dev/kvm`
  (typically via membership in the `kvm` group)

To verify KVM availability:

```bash
# Check kernel module
lsmod | grep kvm

# Check device permissions
ls -la /dev/kvm

# Add user to kvm group (requires logout/login)
sudo usermod -aG kvm $USER
```

**Nested virtualization**: When running inside a VM (e.g., CI runners
on cloud providers), KVM may not be available unless nested
virtualization is enabled on the host hypervisor.

See <https://www.linux-kvm.org/page/Main_Page>

### SLIRP User-Mode Networking

QEMU uses SLIRP user-mode networking by default, which provides:

- **No root required**: Networking works without elevated privileges
- **NAT**: Guest can access the internet through the host
- **Port forwarding**: Host ports are forwarded to guest ports via
  `-netdev user,hostfwd=tcp::HOST_PORT-:GUEST_PORT`
- **No host-to-guest**: The host cannot initiate connections to the
  guest except through forwarded ports

**SSH access**: A random free TCP port on the host is forwarded to
port 22 in the guest. The orchestrator discovers this port and includes
it in the SSH endpoint.

**Performance**: SLIRP has higher latency than TAP/bridge networking
but is sufficient for SSH command execution and file transfer.

**Alternative**: For better networking performance, TAP-based networking
can be configured, but this requires root privileges and bridge setup.

See <https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)>

### Cloud-init via NoCloud ISO

The QEMU/KVM orchestrator provisions VMs using cloud-init's NoCloud
datasource. A small ISO image is created containing:

- `user-data`: Cloud-init YAML configuration (user creation, SSH key
  injection, package installation)
- `meta-data`: Instance metadata (hostname, instance ID)

The ISO is attached to the VM as a CD-ROM drive with the volume label
`cidata`, which cloud-init auto-detects.

**ISO creation tools** (in order of preference):

1. `cloud-localds` (from `cloud-image-utils`)
2. `genisoimage`
3. `mkisofs`

At least one of these must be installed for cloud-init to work.

See <https://cloudinit.readthedocs.io/en/latest/reference/datasources/nocloud.html>

### SSH Key Generation

The orchestrator generates an Ed25519 SSH key pair for each VM during
creation. The public key is injected into the guest via cloud-init,
and the private key is stored in the VM's directory for use by the
orchestrator.

**Permissions**: The private key file must have mode 0600 (owner
read/write only). The orchestrator sets this automatically, but
manual inspection should verify:

```bash
ls -la ~/.ah-vm/qemu/<vm-id>/ssh_key
# Expected: -rw------- 1 user user ... ssh_key
```

### QCOW2 Copy-on-Write Overlays

The orchestrator creates a QCOW2 overlay disk backed by the base
image. This means:

- The base image is never modified (safe for concurrent use)
- Each VM only stores its differences from the base image
- Disk space is allocated on demand (thin provisioning)

**Caveat**: The overlay disk stores a path reference to the base image.
If the base image is moved or deleted, the VM will fail to start.

### Test Image Requirements

For integration testing, the `AH_TEST_QEMU_IMAGE` environment variable
must point to a cloud-init-enabled QCOW2 image. Suitable images can be
obtained from:

- Ubuntu: <https://cloud-images.ubuntu.com/>
- Debian: <https://cloud.debian.org/images/cloud/>
- Fedora: <https://fedoraproject.org/cloud/download>

Example:

```bash
wget https://cloud-images.ubuntu.com/jammy/current/jammy-server-cloudimg-amd64.img
export AH_TEST_QEMU_IMAGE=$PWD/jammy-server-cloudimg-amd64.img
```

## Windows (Hyper-V)

### Administrator Privileges

Hyper-V VM management requires Administrator (elevated) privileges.
All PowerShell cmdlets used by the orchestrator (`New-VM`, `Start-VM`,
`Stop-VM`, `Remove-VM`, etc.) will fail if the process is not running
with elevation.

**Impact on Agent Harbor**: Tests and CLI commands that interact with
Hyper-V must be run from an elevated command prompt or PowerShell
session.

### Generation 2 (UEFI) VMs

The Hyper-V orchestrator creates Generation 2 VMs exclusively.
Generation 2 VMs use UEFI firmware (not BIOS), which provides:

- Secure Boot support (disabled for Linux guests)
- GPT disk partitioning
- PXE boot over standard network adapters
- Larger boot disks (>2 TB)

**Secure Boot**: Generation 2 VMs have Secure Boot enabled by default.
The orchestrator disables Secure Boot for Linux guests because most
Linux cloud images do not have Microsoft-signed bootloaders. If the
guest fails to boot, verify that Secure Boot is disabled:

```powershell
Get-VMFirmware -VMName '<vm-id>' | Select-Object SecureBoot
```

See <https://learn.microsoft.com/en-us/windows-server/virtualization/hyper-v/plan/should-i-create-a-generation-1-or-2-virtual-machine-in-hyper-v>

### Virtual Switch Networking

Hyper-V VMs require a virtual switch for networking. The orchestrator
uses this priority order:

1. **External switch**: Provides full internet and host connectivity
   (bridged to a physical NIC)
2. **Existing `ah-vm-switch`**: Internal switch created by a previous
   orchestrator run
3. **Create `ah-vm-switch`**: New Internal switch (host-to-guest only;
   no internet unless NAT is configured)

**External switch setup**: If an external switch is not configured,
create one via Hyper-V Manager or PowerShell:

```powershell
# List network adapters
Get-NetAdapter | Where-Object Status -eq 'Up'

# Create an external switch (replace 'Ethernet' with your adapter name)
New-VMSwitch -Name "External Switch" -NetAdapterName "Ethernet" -AllowManagementOS $true
```

**Internal switch NAT**: When using an internal switch, configure NAT
for internet access:

```powershell
New-NetIPAddress -IPAddress 172.16.0.1 -PrefixLength 24 -InterfaceAlias "vEthernet (ah-vm-switch)"
New-NetNAT -Name "ah-vm-nat" -InternalIPPrefix 172.16.0.0/24
```

### IP Address Acquisition

Unlike QEMU (which uses port forwarding on localhost), Hyper-V VMs
get their own IP address from the virtual switch. The orchestrator
polls the Hyper-V network adapter for the VM's IP address after boot.

**Timing**: IP acquisition can take 10-60 seconds depending on DHCP
configuration and cloud-init timing. The orchestrator has a 120-second
timeout for IP acquisition.

**Link-local addresses**: The orchestrator ignores link-local addresses
(169.254.x.x) which appear before DHCP assigns a real address.

### SSH via VM IP Address

Hyper-V VMs are accessed via their network IP address (not localhost
port forwarding). This means:

- SSH connects to `<vm-ip>:22` instead of `127.0.0.1:<forwarded-port>`
- The host must be able to route to the VM's network (guaranteed with
  External or Internal switches)
- Firewall rules on both host and guest must allow SSH traffic

**Windows Firewall**: If SSH connections fail, verify that the Windows
firewall allows outbound connections to the VM's subnet.

### Cloud-init ISO Creation

The Hyper-V orchestrator creates cloud-init NoCloud ISOs using one of:

1. **`oscdimg.exe`** (Windows Assessment and Deployment Kit): Preferred,
   standard Windows ISO creation tool
2. **PowerShell IMAPI2**: Fallback using .NET COM objects for ISO
   creation (no external tools required)

To install `oscdimg.exe`:

1. Download the Windows ADK from
   <https://learn.microsoft.com/en-us/windows-hardware/get-started/adk-install>
2. Install only the "Deployment Tools" feature
3. Add the ADK tools directory to `%PATH%`

### VHDX Differencing Disks

Hyper-V uses VHDX differencing disks (analogous to QCOW2 overlays).
The orchestrator creates a differencing VHDX backed by the base image:

```powershell
New-VHD -Path 'disk.vhdx' -ParentPath 'base-image.vhdx' -Differencing
```

**Caveat**: Like QCOW2 overlays, the differencing disk stores a path
reference to the parent. Moving or deleting the base image breaks the VM.

### Test Image Requirements

For integration testing, the `AH_TEST_HYPERV_IMAGE` environment
variable must point to a cloud-init-enabled VHDX image. You can
convert a QCOW2 cloud image to VHDX:

```powershell
# Using qemu-img (if installed)
qemu-img convert -O vhdx ubuntu-jammy-cloudimg-amd64.img ubuntu-cloud.vhdx

# Or use Hyper-V Manager's import functionality
```

### PowerShell Execution Policy

The Hyper-V orchestrator executes PowerShell scripts via
`powershell.exe -NoProfile -NonInteractive -Command`. If the system's
execution policy is too restrictive, cmdlets may fail. Verify:

```powershell
Get-ExecutionPolicy
# Should be RemoteSigned or less restrictive
```

To set the execution policy (requires elevation):

```powershell
Set-ExecutionPolicy RemoteSigned -Scope CurrentUser
```

## Cross-Platform Considerations

### SSH as the Common Interface

All three backends (Lima, QEMU/KVM, Hyper-V) use SSH as the primary
interface for command execution and file transfer. This provides:

- Consistent behavior across platforms
- Standard tooling (ssh, scp, sftp)
- Key-based authentication (no passwords)
- Encrypted communication

The SSH details differ by platform:

| Backend  | SSH Host      | SSH Port | Auth Method            |
| -------- | ------------- | -------- | ---------------------- |
| Lima     | 127.0.0.1     | Dynamic  | Lima-managed keys      |
| QEMU/KVM | 127.0.0.1     | Dynamic  | Auto-generated Ed25519 |
| Hyper-V  | VM IP address | 22       | Auto-generated Ed25519 |

### Cloud-init User

Lima uses the host macOS username as the default SSH user. QEMU/KVM and
Hyper-V create a dedicated `ah` user via cloud-init. When writing
cross-platform automation, use the `ssh_endpoint.user` field from the
orchestrator rather than hardcoding a username.

### VM Boot Times

VM boot times vary significantly by platform and image:

| Backend  | Typical Boot Time | Notes                                     |
| -------- | ----------------- | ----------------------------------------- |
| Lima     | 60-180 seconds    | Includes image download on first use      |
| QEMU/KVM | 30-90 seconds     | Depends on cloud-init modules             |
| Hyper-V  | 30-120 seconds    | Includes IP acquisition and SSH readiness |

### Cleanup on Test Failure

All cross-platform validation tests use RAII-based cleanup guards
(`scopeguard`) to ensure VMs are deleted even when tests panic. This
prevents stale VMs from accumulating on the system. If a test is
interrupted (e.g., by SIGKILL), manual cleanup may be needed:

```bash
# Lima
limactl delete --force <vm-name>

# QEMU/KVM
rm -rf ~/.ah-vm/qemu/<vm-id>

# Hyper-V (PowerShell, elevated)
Remove-VM -Name '<vm-id>' -Force
```
