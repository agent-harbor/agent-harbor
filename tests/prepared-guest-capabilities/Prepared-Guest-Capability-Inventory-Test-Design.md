<!--
Copyright 2026 Schelling Point Labs Inc
SPDX-License-Identifier: AGPL-3.0-only

cspell:words Incus WinRM libvirt qemu
-->

# Prepared Guest Capability Inventory Test Design

## Scope

This milestone adds a Linux-verifiable prepared guest capability and inventory
contract for the M6 package-upgrade harness. Docker prepared images and the
process-safe lease helper already exist. This test adds the missing host-side
inventory layer that records which prepared guest backends are runnable on the
current host and validates that prepared guest records can be selected safely
before any restore or package-upgrade workload is attempted.

This is a contract and validation milestone. It does not run Incus restores,
VM restores, macOS package upgrades, Windows package upgrades, AppImage
auto-update, or the full M6 release gates.

## Host Capability Detection

`run-prepared-guest-capabilities-test.sh` creates unique evidence under:

```text
target/test-logs/prepared-guest-capabilities/<run-id>/
```

The host detector probes real local tools where possible:

- Docker: `docker --version` and `docker info`.
- Incus: `incus version` and the first successful daemon reachability probe
  from `incus project list --format=json`, `incus info --format json`, or
  plain `incus info`.
- QEMU/libvirt VM support: `qemu-system-x86_64`, `/dev/kvm`, `virsh`, and
  `ssh`.
- Remote host transports: `ssh` for macOS and Windows SSH profiles, plus
  Windows remoting commands such as `pwsh`, `powershell`, `winrs`, or
  `evil-winrm` when present. A configured SSH host profile is runnable only
  after a bounded SSH probe succeeds. A configured WinRM profile is runnable
  only after a bounded, non-mutating command runs on the guest through the
  configured WinRM transport and credentials (for example
  `[System.Environment]::OSVersion` and `$env:PROCESSOR_ARCHITECTURE` through
  `Invoke-Command`) and exits 0; its output is recorded as the guest's OS and
  architecture. A TCP connection to the endpoint alone is recorded as
  `reachable`, not runnable.

Unavailable backends are not treated as skipped tests. They are recorded in
`host-capabilities.json` with explicit reasons, and any prepared guest record
that claims to be runnable without matching host capability evidence fails the
validator.

## Inventory Contract

The generated inventory is intentionally cross-backend. Each record has:

- `guest_id`: stable lease identity.
- `backend`: one of `docker`, `incus`, `qemu-vm`, `macos-ssh-host`,
  `windows-ssh-host`, or `windows-winrm-host`.
- `base_artifact_id`: the base image, snapshot, VM snapshot, or host profile the
  guest starts from. A scheme that names a content-addressed artifact (a Docker
  image ID) identifies its contents; a scheme that names a snapshot or a profile
  identifies only the name, and the executor that restores it must verify that
  the named artifact is the one the inventory recorded before it runs anything.
- `resource_id`: mutable runtime resource, host endpoint, image tag, or VM
  domain id.
- `restore_mode` and `cleanup_mode`: the executor action required before and
  after a test run.
- `mutable_resource`: whether the resource requires exclusive lease ownership.
- `labels`: exact-match selectors, including backend, operating system,
  architecture, package/platform family, remote execution mode, and
  systemd/FUSE requirements where relevant.
- `operator_metadata`: owner, runbook, evidence directory, and maintenance
  notes.
- `runnable_claim`, `capability_evidence_refs`, and `unavailable_reasons`:
  explicit runtime claim and the host evidence supporting or rejecting it.

The validator accepts these base artifact id schemes:

- `docker-image:<image>@agent-harbor-fingerprint:sha256-<hex>`
- `incus-image:<image>@sha256:<hex>`
- `incus-snapshot:<project>/<instance>@<snapshot>`
- `vm-snapshot:libvirt/<domain>@<snapshot>`
- `host-profile:<os>/<profile>`

The inventory contains Docker, Incus image, Incus snapshot, QEMU/libvirt VM
snapshot, macOS SSH host profile, Windows SSH host profile, and Windows WinRM
host profile examples.

## Selector Semantics

Selectors use the same exact-match label model as
`with-prepared-guest-lease.sh`: every requested key must exist in a record's
labels and must match the requested string value. Quarantined records are
excluded from availability.

The validator proves:

- selectors identify exactly the expected record ids;
- duplicate mutable records with identical labels are allowed only when both
  `guest_id` and `resource_id` are distinct;
- a mutable `resource_id` is unique across the whole inventory, even when
  records have different selectors;
- quarantined records are not available even when their labels match; and
- unavailable backends do not make records runnable.

## Fail-Closed Fixtures

The test includes negative fixture inventories. Each fixture must fail with the
expected validation code. Covered failures include:

- missing required fields;
- unknown backend names;
- invalid base artifact ids for each supported backend;
- duplicate mutable resources, including duplicate mutable resources hidden
  behind different selectors;
- selector mismatches;
- quarantined records selected as available; and
- runnable claims that lack host capability evidence or backend capability.

The test passes only when the valid inventory is accepted, every negative
fixture is rejected for the expected reason, and the final summary records
unavailable backends honestly.

## Remaining Work

This milestone does not restore or run any non-Docker guest. The next
prepared-guest work remains:

- Incus image/snapshot restore and cleanup executors;
- QEMU/libvirt VM snapshot restore and cleanup executors;
- macOS disposable host or VM restore recipes;
- Windows disposable host or VM restore recipes;
- integration between the inventory, lease helper, and full package-upgrade
  harness; and
- full M6 release gates over real package-manager upgrade workloads.
