# Lima VM Setup — Linux Images for macOS Multi-OS Testing

> **DEPRECATED**: This document has been superseded by
> [VM-Orchestration-Overview.md](VM-Orchestration/VM-Orchestration-Overview.md).
> The new approach uses standard Agent Harbor installation on any Linux distro
> rather than Nix-based layered images. See the VM Orchestration spec for
> current VM provisioning methods including remote provisioning via
> `ah executor provision` and optional pre-built ZFS images.
>
> **Scope note (2026-05-31)**: Lima remains the recommended backend for
> _Linux guests on macOS hosts_. For _macOS guests on macOS hosts_ Agent
> Harbor uses [Tart](../Research/Tart-Based-macOS-VM-Provisioning.md)
> instead — Lima's v2.1 macOS-guest mode is still experimental, whereas
> Tart has mature upstream golden images, OCI-based distribution, and no
> Nix dependency on the user side. Tart and Lima are complementary on
> a Mac host, not alternatives.

## Summary

Define Lima VM image variants for agent-harbor multi-OS testing on macOS. All variants use Nix for agent-harbor components to ensure consistency across image types.

## VM Image Variants

### Alpine + Nix

- **Base**: Alpine Linux (minimal footprint)
- **Purpose**: Nix-first development environment
- **Package management**: Nix for all development tools and agent-harbor components
- **Target users**: Developers preferring declarative, reproducible environments

### Ubuntu LTS

- **Base**: Ubuntu 22.04/24.04 LTS
- **Purpose**: Maximum compatibility and familiar tooling
- **Package management**: APT for system packages, Nix for agent-harbor components, wide range of pre-installed package managers and language version managers for quick set up specific dependencies.
- **Target users**: General development teams wanting conventional Linux environment

## Common Requirements

All images include:

- **agent-harbor tooling**: Installed via Nix for version consistency
- **Filesystem snapshots**: ZFS or Btrfs support for Agent Time-Travel
- **Multi-OS integration**: SSH access via HTTP CONNECT; no dynamic VPNs required
- **Development essentials**: Git, build tools, terminal multiplexers

## Build Components

### Shared Infrastructure

- Common provisioning scripts (reused from Docker container setup)
- Nix flake for agent-harbor tools

Implementation Plan: See [Lima-VM-Images.milestones.org](../milestones/Lima-VM-Images.milestones.org) for milestones, success criteria, and CI strategy.

### Deliverables

- Published QCOW2 images for Alpine+Nix and Ubuntu LTS variants
- Cloud-config and build scripts under `infra/lima/`
- Documentation snippet for `ah lima images fetch`
- CI job covering boot + agent enrollment regression
