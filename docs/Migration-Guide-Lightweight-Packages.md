# Migration Guide: Native Linux Packages

This guide covers how Agent Harbor's Linux packages are named and built, what changed, and how to
move a host from an earlier package. The authoritative text is
[Packaging § Linux Packaging](../specs/Packaging.md#linux-packaging) and
[PKG-AREQ10](../specs/Packaging.md#pkg-areq10-agent-harbor-is-one-package-and-a-name-and-version-identify-one-file-statusapproved).

## Summary

Agent Harbor is **one package**, `agent-harbor`, in every Linux format (`.deb`, `.rpm`, Arch,
`.apk`). It carries the CLI core (`ah`, `oq`, the snapshot daemon, `llm-api-proxy`, ah-lib) and the
Electron desktop app together, because the CLI's browser automation (`ah agent ask-expert`,
`ah browser`, `ah ask`, the cloud-agent adapters) runs in the app's automation host. It installs
two component packages at its own version:

| Package                 | Contents                                                                                                                                                              | Install it yourself?                           |
| ----------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------- |
| `agent-harbor`          | `ah`, `oq`, `ah-mcp-connector`, `ah-fs-snapshots-daemon`, `llm-api-proxy`, Appium, ah-lib, the Electron app, the snapshot daemon's units, the desktop entry and icons | Yes: this is the package                       |
| `agent-harbor-fs`       | `agentharborfs-fuse`, `agentharborfs-daemon`, the AgentHarborFS interpose shim                                                                                        | Only for AgentHarborFS mounts without the rest |
| `agent-harbor-ai-tools` | `codex`, `codex-acp`, `claude-code-acp`                                                                                                                               | No: `agent-harbor` installs it                 |

All three are built with nFPM from the portable binaries and declare their system dependencies. The
desktop app's AppImage is the only package electron-builder builds for Linux.

## What Changed

### Up to v0.6.17

- `agent-harbor-cli`, a CLI-only package, was published beside `agent-harbor`, and the install
  script offered it as a `--variant`. It had no users.
- electron-builder also built an `agent-harbor` `.deb` and `.rpm` of the desktop app, under the
  file names `agent-harbor-gui_<version>_<arch>.deb` and `agent-harbor-gui-<version>.<arch>.rpm`.
  The YUM repository served it beside the nFPM `agent-harbor`, so two different `agent-harbor`
  0.6.17-1 x86_64 packages were offered and `dnf` installed either one. electron-builder's package
  had no `/usr/bin/ah`.
- The nFPM `agent-harbor` carried the AgentHarborFS files that `agent-harbor-fs` also installs, and
  hard-depended on `sway`, `ffmpeg`, `tesseract-ocr` and `chromium`.
- The Homebrew tap had a CLI-only formula beside the cask.

### From the release after v0.6.17

- `agent-harbor-cli` is retired: it is not built, and the repositories no longer carry it. The
  install script's `--variant` is retired too (`--variant agent-harbor` is accepted and does
  nothing; any other value exits 2).
- electron-builder builds no Linux `.deb` or `.rpm`. The nFPM `agent-harbor` installs the desktop
  integration electron-builder's package did: the desktop entry, the icons,
  `/usr/bin/agent-harbor-gui`, the `chrome-sandbox` mode the host needs, the desktop and MIME
  databases, and an AppArmor profile where AppArmor restricts user namespaces (Ubuntu 24.04 and
  later).
- `agent-harbor` depends on `agent-harbor-fs` and `agent-harbor-ai-tools` of its own version and no
  longer carries their files.
- The dependencies come in tiers. Hard: `tmux`, the two components and the libraries the bundled
  Electron executable links (GTK 3, NSS, the sound library, ...). Recommended: the desktop-automation stack
  (`sway`, `wtype`, `grim`, `wf-recorder`, `ffmpeg`, `tesseract`), `nodejs` and a system
  `chromium`. Arch has no optional dependencies, so they are hard there. The `.apk` declares no GUI
  library: the bundled Electron is a glibc build and does not run on musl.
- The Homebrew formula is retired in favour of the cask (`brew install --cask agent-harbor/tap/agent-harbor`).
- A release refuses a repository input with two files of one package name, version and
  architecture, or with a package no nFPM config declares (`just check-repo-package-names`).

## Migration Steps

### From the APT, YUM, Arch or Alpine repository

**No action is needed.** The next `apt upgrade`, `dnf upgrade`, `pacman -Syu` or `apk upgrade`
moves an earlier `agent-harbor` to the new one with its two components, as an ordinary upgrade: the
AgentHarborFS files pass to `agent-harbor-fs`, a snapshot socket you enabled stays enabled, and no
removal script runs. A host where `dnf` had chosen electron-builder's `agent-harbor` 0.6.17-1
upgrades to the nFPM one the same way; `/opt/Agent Harbor/` is removed with it, and an AppArmor
profile its install script left at `/etc/apparmor.d/agent-harbor-gui` is removed too.

### From agent-harbor-cli

Install `agent-harbor`. It conflicts with `agent-harbor-cli`, so the package manager replaces it in
the same transaction (`dnf` asks for `--allowerasing` to remove the conflicting package):

```bash
sudo apt install agent-harbor                     # Debian, Ubuntu
sudo dnf install --allowerasing agent-harbor      # Fedora, RHEL
```

The removal runs `agent-harbor-cli`'s final-removal script, which stops the snapshot daemon. Enable
its socket again afterwards if you used it:

```bash
sudo systemctl enable --now ah-fs-snapshots-daemon.socket
```

### On a host without a display (a server or CI)

The desktop-automation stack is a recommendation, so you can leave it out:

```bash
sudo apt install --no-install-recommends agent-harbor
sudo dnf install --setopt=install_weak_deps=False agent-harbor
```

`ah`, `oq` and the daemon work without it. A command that needs the browser automation host then
fails with a message that names what is missing: the app, a library the app links, or `sway` on a
host with neither `WAYLAND_DISPLAY` nor `DISPLAY`. `ah health` lists the same. Install `sway`
alone (`sudo apt install sway`) to run browser automation headless.

### With the install script

```bash
curl -fsSL https://install.agent-harbor.com | sh
```

It installs `agent-harbor` (and `tmux`) from the APT, YUM, Arch or Alpine repository, and nothing
else. `--variant agent-harbor-cli` and `--variant agent-harbor-fs` now exit 2 and install nothing.
On NixOS it prints how to enable the Agent Harbor NixOS module from the `agent-harbor/nixpkgs` fork,
and installs nothing.

### From a downloaded package

Download the three packages of one version and format from the release and install them together:

```bash
sudo apt install ./agent-harbor_<version>-1_amd64.deb ./agent-harbor-fs_<version>-1_amd64.deb \
  ./agent-harbor-ai-tools_<version>-1_amd64.deb
sudo dnf install ./agent-harbor-<version>-1.x86_64.rpm ./agent-harbor-fs-<version>-1.x86_64.rpm \
  ./agent-harbor-ai-tools-<version>-1.x86_64.rpm
```

Without a package manager, use the portable tarball (CLI only) or the AppImage (the desktop app).

### From the Homebrew formula

```bash
brew uninstall agent-harbor
brew install --cask agent-harbor/tap/agent-harbor
```

## The Nix Bundler Package

`agent-harbor-fs-nix` (`.deb` and `.rpm`, about 23 MB) is the only package the release still builds
with the Nix bundler. It is a self-contained AgentHarborFS for hosts without `fuse3`, published as a
release asset and never in a repository (PKG-AREQ1). The full-suite bundle is no longer built
(2026-11-18).

## Sizes

v0.6.17's `.deb` files, before the size follow-ups of BPP-M2p: `agent-harbor` 359 MB (1.14 GB
installed), `agent-harbor-ai-tools` 221 MB (0.81 GB installed), `agent-harbor-fs` 4.9 MB (16 MB
installed). The earlier "15-20 MB" figure for the native packages was never true of the full set.

## Build Commands

For developers building packages locally:

```bash
just bundle-deb              # agent-harbor .deb
just bundle-rpm              # agent-harbor .rpm
just bundle-deb-all          # the three .deb packages
just bundle-rpm-all          # the three .rpm packages
just check-nfpm-packages dist          # the release's checks of the twelve packages
just check-repo-package-names dist     # one package file per name, version and architecture

just bundle-deb-fs-nix       # agent-harbor-fs-nix .deb
just bundle-rpm-fs-nix       # agent-harbor-fs-nix .rpm
```

## Troubleshooting

### Which packages are installed

```bash
dpkg -l 'agent-harbor*'      # APT
rpm -qa 'agent-harbor*'      # DNF
```

A host should have `agent-harbor`, `agent-harbor-fs` and `agent-harbor-ai-tools` at one version,
and no `agent-harbor-cli`.

### "fuse3 not found"

`agent-harbor-fs` depends on `fuse3`. Install it from the distribution and retry:

```bash
sudo apt install fuse3     # or: sudo dnf install fuse3
```

### The desktop app does not start in a sandboxed environment

On Ubuntu 24.04 and later, Electron's sandbox needs the AppArmor profile the package installs at
`/etc/apparmor.d/agent-harbor`; check it is loaded with `sudo aa-status | grep agent-harbor`. Where
unprivileged user namespaces do not work at all, the package makes `chrome-sandbox` setuid root
instead.

## Related Documentation

- [Installing and Upgrading](./Installing-And-Upgrading.md) - activation and upgrades
- [Linux Repository Setup](./Linux-Repository-Setup.md) - setting up the APT and YUM repositories
- [Linux Binary Portability](./Linux-Binary-Portability.md) - how the portable binaries work
- [Release Checklist](./Release-Checklist.md) - the release process, including packaging
