# Windows VM Configuration

This directory contains configuration files for Windows VM automation.

## Windows ISO Requirements

Due to Microsoft licensing restrictions, Windows ISO files cannot be distributed
or downloaded automatically. Users must provide their own Windows ISO obtained
through legitimate channels.

### Obtaining a Windows ISO

1. **Microsoft Download Page**: <https://www.microsoft.com/software-download/>
   - Windows 10: <https://www.microsoft.com/software-download/windows10ISO>
   - Windows 11: <https://www.microsoft.com/software-download/windows11>

2. **Visual Studio Subscription** (for developers):
   - <https://my.visualstudio.com/Downloads>

3. **Volume Licensing Service Center** (for enterprise):
   - <https://www.microsoft.com/Licensing/servicecenter/>

### ISO Validation Requirements

The `validateWindowsISO` function in `iso-fetchers.nix` checks for:

1. **Required files** (at least one must be present):
   - `boot.wim` - Windows boot image
   - `install.wim` - Windows installation image

2. **EFI boot files** (recommended for UEFI boot):
   - `bootx64.efi` - 64-bit EFI bootloader
   - `bootia32.efi` - 32-bit EFI bootloader

3. **Standard structure**:
   - `sources/` directory

### Supported Windows Versions

The VM infrastructure is designed to work with:

- Windows 10 (version 1903 or later recommended)
- Windows 11
- Windows Server 2019
- Windows Server 2022

## VirtIO Drivers

Windows does not include drivers for VirtIO devices by default. To achieve
good performance in QEMU/KVM, the VirtIO drivers must be loaded during or
after Windows installation.

### What are VirtIO Drivers?

VirtIO drivers provide paravirtualized device support for:

- **viostor** - Block/storage device driver (required for disk access)
- **netkvm** - Network adapter driver (required for network access)
- **vioserial** - Serial port driver (for host-guest communication)
- **balloon** - Memory ballooning driver (for dynamic memory management)
- **qemu-ga** - QEMU Guest Agent (for VM management commands)

### Obtaining VirtIO Drivers

The VirtIO drivers ISO is automatically fetched by the `virtio-win-drivers`
package in `flake.nix`. This ISO is provided by the Fedora project:

- **URL**: <https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/stable-virtio/virtio-win.iso>
- **GitHub**: <https://github.com/virtio-win/virtio-win-pkg-scripts>

To build the drivers ISO:

```bash
nix build .#virtio-win-drivers
```

### Loading VirtIO Drivers During Installation

For Windows to recognize VirtIO disks during installation:

1. Attach both the Windows ISO and VirtIO drivers ISO to the VM
2. When Windows asks "Where do you want to install Windows?", click "Load driver"
3. Browse to the VirtIO ISO and select the appropriate driver:
   - For Windows 10/11 64-bit: `viostor/w10/amd64/`
   - For Windows Server: `viostor/2k22/amd64/` (or appropriate version)
4. After loading the driver, the VirtIO disk should appear

### Post-Installation Driver Setup

After Windows is installed, install all remaining VirtIO drivers:

1. Open Device Manager
2. For each device with missing driver (yellow exclamation mark):
   - Right-click > Update driver
   - Browse to VirtIO ISO
   - Let Windows search subdirectories

Alternatively, run the installer from the VirtIO ISO:

- `virtio-win-guest-tools.exe` - Installs all drivers and QEMU Guest Agent

## References

- [VirtIO-Win GitHub](https://github.com/virtio-win/virtio-win-pkg-scripts)
- [Fedora VirtIO-Win Downloads](https://fedorapeople.org/groups/virt/virtio-win/direct-downloads/)
- [QEMU VirtIO Documentation](https://www.qemu.org/docs/master/system/devices/virtio.html)
- [Quickemu Windows Support](https://github.com/quickemu-project/quickemu)
