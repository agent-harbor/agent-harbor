<!-- Copyright 2026 Schelling Point Labs Inc -->
<!-- SPDX-License-Identifier: AGPL-3.0-only -->

---

title: Cloud VM Base Images — naming, versioning, and per-cloud distribution
status: SC13 (shipped) — adapters live; image-publishing pipeline still Phase-2 (CV15)
last_updated: 2026-11-21

---

## Summary

This document is the **AH-side specification** for how Agent Harbor
publishes, versions, and distributes its **base VM images** across the
ten cloud backends covered by the Cloud-VM-Adapters campaign
([Cloud-VM-Adapters.md](Cloud-VM-Adapters.md)). It defines:

- A single, cloud-agnostic **naming convention** every adapter relies
  on to resolve `image_ref` values.
- The **lifecycle** (publish, supersede, deprecate, garbage-collect)
  applied uniformly across clouds.
- A **per-cloud distribution table** that maps the convention onto
  AWS AMIs, GCE Image Families, Azure ACG, OCI Images, Hetzner
  Snapshots, OVH/OpenStack Glance images, DigitalOcean snapshots,
  Kubernetes/KubeVirt container disks, Nomad HTTP artifacts, and
  OpenStack Glance images.
- The contract with the `build_image` op
  ([Cloud-VM-Adapter-Protocol.md §3.11](Cloud-VM-Adapter-Protocol.md))
  so that adapters that can publish a new image inline behave
  identically.
- A canonical **OCI fallback** path for clouds without a native image
  registry.

The companion document
[`metacraft/ah-vm-image-templates/docs/cloud-image-distribution.md`](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/cloud-image-distribution.md)
covers the actual publishing pipeline — Packer templates, per-cloud
upload scripts, CI integration, credential management. This document
covers everything visible from the AH side (what an adapter resolves,
what users see in cloud consoles, how multi-region and cost work).

## 1. Naming convention

Every base image AH publishes follows:

```
agent-harbor-base-<arch>-<version>
```

where

| Token       | Allowed values                                              |
| ----------- | ----------------------------------------------------------- |
| `<arch>`    | `x86_64`, `aarch64` (Phase 1; `riscv64` reserved per §3.11) |
| `<version>` | An AH release version, normalized to `YYYY.MM.DD[.HHMM]`    |

Examples:

```
agent-harbor-base-x86_64-2026.06.10
agent-harbor-base-aarch64-2026.06.10
agent-harbor-base-aarch64-2026.06.10.1430    # same day, second build
```

The naming applies **uniformly** across all ten clouds. What differs
per cloud is the **namespace** the string lives in (e.g., AWS AMI
`Name` tag, GCE image-family member name, OCI tag, OCI image
display-name, Glance image name, GHCR tag) — the substring after
`agent-harbor-base-` is always identical. The exact mapping is in §4.

A few clouds layer extra cloud-managed identifiers on top of the AH
name (AWS issues an opaque `ami-<random>`, OCI an `ocid1.image…`); in
those cases the `agent-harbor-base-…` string is carried via a `Name`
tag or display-name and `image_ref` resolution is by tag query, not by
the cloud-native id. Adapters MUST surface both:

- The AH-canonical name (`agent-harbor-base-x86_64-2026.06.10`).
- The cloud-native id (the AMI id, OCID, ACG version URI, GHCR digest,
  etc.) — opaque to AH but stored in `recordings_index` so that
  `destroy` and audit operations can address the exact artifact that
  was launched.

### 1.1 Image families and aliases

Several clouds (GCE Image Families, Azure ACG "latest", Glance image
aliases, DO Marketplace slugs) offer a **rolling pointer** abstraction
that resolves to "the newest non-deprecated member". AH publishes one
family per arch:

```
agent-harbor-base-<arch>     # alias → newest non-deprecated agent-harbor-base-<arch>-<version>
```

For clouds without first-class families, the adapter implements the
same semantic in software: query images by tag `ah-channel=stable`
and pick the highest `ah-version`, compared field by field as numbers
on the normalized `YYYY.MM.DD[.HHMM]` form (so `2026.06.10.1430` is
newer than `2026.06.10`). Equal versions are ordered by the cloud's
creation time, newest first, then by the cloud-native id, so the pick
never depends on the order the cloud lists images in. When no image
matches, the lookup fails and lists every candidate it saw with the
reason it was passed over. The AWS lookup is specified in
[Cloud-VM-Adapters.md § "Base image lookup"](Cloud-VM-Adapters.md#base-image-lookup).

## 2. Versioning and lifecycle

### 2.1 Cadence

- AH cuts a base-image release **on every AH minor release** (matching
  the `ah` CLI release cadence). Patch releases of `ah` do **not**
  trigger a base-image rebuild unless the patch touches one of the
  contents listed in §3.
- A maintainer can cut an out-of-band base-image release by tagging
  `base-image-YYYY.MM.DD` on the `ah-vm-image-templates` repo; this
  runs the publishing pipeline without an `ah` release.

### 2.2 Promotion channels

Each image is published to exactly one of three channels via a
per-cloud tag (`ah-channel`):

| Channel  | Meaning                                                            |
| -------- | ------------------------------------------------------------------ |
| `edge`   | Built from `ah-vm-image-templates@main`. Auto-deprecated after 7d. |
| `stable` | Built from a tagged release. Default for `image_ref` lookup.       |
| `lts`    | Manually promoted; supported for 1 year.                           |

Adapters resolving `image_ref = "agent-harbor-base-<arch>"` default to
the newest `stable` image. Callers may pin to a specific
`<version>` or pass `image_ref = "agent-harbor-base-<arch>@edge"`.

### 2.3 Supersession and deprecation

Publishing a new `stable` image atomically performs:

1. Upload the new image artifact.
2. Replicate to the target regions (§4, §8).
3. Update the `agent-harbor-base-<arch>` family/alias to point at the
   new version.
4. Mark the previous `stable` image as **deprecated** using the
   cloud-native deprecation primitive where one exists
   (GCE `gcloud compute images deprecate --state=DEPRECATED`,
   Azure `endOfLifeDate`, OCI `imageLifecycleState`, AWS `deprecate-image`).
5. Older images already marked `DEPRECATED` for ≥ retention window are
   transitioned to `OBSOLETE`/`DELETED` per the cloud's vocabulary.

A deprecated image **MUST still be launchable** for at least 30 days
to allow in-flight workspaces to rebuild from a starting point.

### 2.4 Retention

The default retention policy is **keep the last N=3 `stable` minor
releases plus all `lts` images**. Older `stable` images are deleted
after 90 days. `edge` images are auto-deleted after 7 days.

The retention runner is the same per-cloud publish script (§7) invoked
with `--retention-sweep`. It is idempotent and safe to run from CI on
every release.

## 3. Base-image contents

The AH base image is **Layer 2** in the layered taxonomy from
[`metacraft/ah-vm-image-templates/docs/layered-image-architecture.md`](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md).
Its sole job is to take a pristine OS image and add everything an AH
workspace needs **before** project-specific tooling is layered on top.

Every AH base image — regardless of cloud — contains:

<!-- Rows "agent user", "Snapshot provider", "Agent Harbor app + FSKit extension", "WinFsp + AgentHarborFS host" and "Execution-environment marker" amended by D10, D12, D13, D14 and the macOS guest change; approved by Zahary Karadjov, 2026-11-21 (G6 v5). -->

| Component                                            | Source                                            | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| ---------------------------------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `ah` CLI                                             | AH release artifact for the build's `<version>`   | Installed to `/usr/local/bin/ah`; verified via `ah --version` in the Packer golden-verify gate.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| `agent` user                                         | `scripts/create-agent-user.sh`                    | UID and GID 605 on Linux and macOS (home `/home/agent`, or `/Users/agent` on macOS); a local account named `agent` on Windows, identified by name; sudo NOPASSWD for the AH bootstrap path only; the home is the workspace home.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                         |
| `ah-enroll` user + `ah-enroll-{admin,client}` groups | `scripts/create-ah-enroll-user.sh`                | Per [Executor-Enrollment.md §2.3.1](Executor-Enrollment.md#231-access-control-unix-groups): `ah-enroll` is the daemon's own UID (owns `/var/lib/ah/bootstrap.json` and the identity material), `ah-enroll-admin` gates the operator forms of `ah login`, `ah-enroll-client` gates the IPC sockets local agent processes connect to. The IMDS firewall (per Bootstrap-Wire §6) permits only the `ah-enroll` UID.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                          |
| SSH host keys                                        | Regenerated on first boot via cloud-init          | The base image ships **no** baked-in host keys (cloud-init `ssh_genkeytypes`).                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                           |
| `~admin/.ssh/authorized_keys`                        | **empty** at image-bake time                      | Populated on first boot by the bootstrap script from `BootstrapPayload.creator.ssh_authorized_key` only (per [Bootstrap-Wire §4](Cloud-VM-Bootstrap-Wire.md#4-canonical-in-guest-read-path)); Packer-time guard fails build if non-empty.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                |
| `admin` user password                                | unset; `PasswordAuthentication no` in sshd_config | Image MUST NOT ship with a default password; Packer-time guard fails build if `admin:admin` or any shadow password survives.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                             |
| `spire-agent` (Linux)                                | `scripts/install-spire-agent.sh`                  | SPIFFE Workload API daemon; receives X.509 SVIDs after enrollment redeems the bootstrap token. On macOS the equivalent role is the file-IDP path written by `ah-enroll`.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| AH systemd units                                     | `install-ah-linux.sh`                             | Two units, regardless of how many AH servers the operator eventually enrolls this VM with (per [Executor-Enrollment.md §2.2](Executor-Enrollment.md#22-multi-server-enrollment-per-executor-multiplexed-inside-one-daemon) the enrollment-daemon multiplexes them in one process). `ah-bootstrap.service` (oneshot; reads carrier per [Bootstrap-Wire §4](Cloud-VM-Bootstrap-Wire.md#4-canonical-in-guest-read-path), scrubs per §6, seeds one entry into `/var/lib/ah/enrollment-daemon/enrollments.toml`). `ah-enrollment-daemon.service` (long-lived; runs `ah server enrollment-agent --state-dir /var/lib/ah/enrollment-daemon` — redeems any entry whose SVID is missing on first startup, then maintains a QUIC connection per enrollment + AHR push/pull streams for all of them; phases 2-3 are one process per [Bootstrap-Wire §9](Cloud-VM-Bootstrap-Wire.md#9-bootstrap-lifecycle-and-handoff-to-the-enrollment-agent-daemon)). `ah-shutdown-timer.service` (TTL guard). Operators wanting the VM to phone home to additional servers post-boot run `ah login --server`, per [Executor-Enrollment.md §2.3](Executor-Enrollment.md#23-data-driven-enrollment-management--ah-login) — no image rebuild needed. |
| Snapshot provider                                    | image template (see §3.2)                         | The guest OS's configured snapshot provider, pre-installed, configured and running at boot: Btrfs (default) or ZFS on Linux, AgentHarborFS over WinFsp on Windows, AgentHarborFS over FSKit on macOS. Required for every VM guest image; see §3.2.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| In-VM metadata-source shim                           | `scripts/install-metadata-shim.sh`                | Single binary that abstracts AWS IMDS / GCE / Azure / Hetzner / DO metadata endpoints behind one API. Used by `ah-bootstrap.service` to locate the user-data carrier and by `ah-enrollment-daemon.service` to fetch IID-style enrollment proofs at Phase-2 redemption time.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                              |
| IMDS firewall rules                                  | `install-imds-firewall.sh`                        | Per [Bootstrap-Wire §6](Cloud-VM-Bootstrap-Wire.md#6-imds-leak-guards-in-image): `iptables`/`ip6tables` (or `nft`) rules rejecting `169.254.169.254` and `fd00:ec2::254` for every UID except root (cloud-init reads the metadata as root) and the `ah-enroll` and `spire-agent` UIDs. The script and `ah-imds-firewall.service` live in `packaging/sc27-base-images/ubuntu/`; every Linux session image installs them (`install-ah-session-services.sh`, or `nix/nixos-modules/ah-imds-firewall.nix` on NixOS), and the enrollment agent, which starts the sessions, is bound to the unit and verifies the rules before it starts. macOS equivalent: virtio-fs share is unmounted post-read; no IMDS to firewall.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| Agent Harbor app + FSKit extension (macOS only)      | image template (see §3.2)                         | The signed Agent Harbor app in `/Applications`, its FSKit extension registered and enabled, and `ah-fs-snapshots-daemon` as a LaunchDaemon; see §3.2.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| WinFsp + AgentHarborFS host (Windows only)           | image template (see §3.2)                         | WinFsp at the version `install/install.ps1` pins, `agentharborfs-winfsp-host.exe`, and a boot-time service that keeps the host mounted; see §3.2.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| Execution-environment marker                         | image template                                    | `execution-environment = "vm-guest"` at system scope (enforced), and `AH_EXECUTION_ENVIRONMENT=vm-guest` in the environment of the bootstrap and enrollment services.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                    |
| `ah-bootstrap` LaunchDaemon (macOS only)             | `scripts/install-macos-bootstrap-daemon.sh`       | Reads `bootstrap.json` from the `ah-bootstrap` virtio-fs share, unmounts the share, hands off to `ah-enroll`. The macOS counterpart to `ah-bootstrap.service` on Linux.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |

Only the AWS session base image installs agent CLIs: pinned ones, starting
with OpenCode ([§3.0, Agent CLIs](#agent-clis)). No other base image
installs the agentic toolchain yet (`claude-code`, `codex`, `cursor-cli`,
`gemini-cli`, `github-copilot-cli`, `goose`, `windsurf`, `amp`,
`qwen-code`). Seeding a Nix profile at Packer time is proposed in
layered-image-architecture.md §"What Layer 2 must add: third-party agentic
toolchain" and not implemented; until it is, the other templates install
only the `ah` CLI, and the agent-harbor dev-VM recipe copies the host's
`codex` into `/usr/local/bin` (`.ah/vm-recipe.toml`, stage SC6).

The macOS image additionally has the **two interactive steps**
described in layered-image-architecture.md §"Headless dev-mode
activation" pre-baked (Packer-side AppleScript provisioner clicks
through the dev-mode dialog at build time). On the SIP-enabled base the
template forks, FSKit is enabled by the per-user enabled-modules file instead
(§3.2, P8, decided 2026-11-23).

### 3.0 The AWS session base image

The AWS image is built by the Packer template
`infra/packer/aws-session-base.pkr.hcl` (builder `amazon-ebs`) from
Canonical's Ubuntu 24.04 LTS AMI. It carries the `ah` CLI
(`/usr/bin/ah`), the bootstrap unit (`ah-bootstrap-from-carrier.service`),
the enrollment agent (`ah-server-enrollment-agent.service`) and the pinned
agent CLIs ([Agent CLIs](#agent-clis), below), and the
template applies these tags to the AMI and its snapshots, which the AWS
launcher selects by:

| Tag          | Value                                |
| ------------ | ------------------------------------ |
| `Name`       | `agent-harbor-base-<arch>-<version>` |
| `ah-name`    | `agent-harbor-base-<arch>`           |
| `ah-arch`    | `<arch>` (`x86_64`, `aarch64`)       |
| `ah-channel` | `edge`, `stable` or `lts`            |
| `ah-version` | `YYYY.MM.DD[.HHMM]`                  |

The template's `extra_tags` variable adds further tags to everything the
build creates (the builder instance, its volume, temporary key pair and
security group, the AMI and its snapshots), so a build run for a test can
be torn down by its own tag; it cannot replace `Name` or an `ah-*` tag.
A new image is published to `edge`; `stable` and `lts` are promotions
(§2.2). The template's provisioning steps are the scripts that provision
every Ubuntu (Family B) session guest, so the AMI, the Family B OCI image
(§3.1) and a local test VM cannot drift apart: `infra/packer/scripts/install-ah.sh`
installs `ah` (from the release channel, or a given build), and
`packaging/sc27-base-images/ubuntu/install-ah-session-services.sh` creates
the accounts, the sudoers bridge and the units, and installs the IMDS
firewall (the table above), which the enrollment agent is bound to and
verifies before it starts; `harden-ssh.sh` and
`cleanup.sh` then remove cloud-init state, host keys and the build's SSH
key. The template validates offline (`tests/packer-session-image/run.sh`),
and the scripts are proven on a local VM booted from the same Ubuntu cloud
image, whose guest enrolls with a local server and runs a session
(`tests/nsp10-session-guest/run.sh`). The other components of the table
above (Nix toolchain closure, spire-agent, metadata shim) are not yet part
of this image.

#### Agent CLIs

<!-- Operator decision of 2026-11-24, relayed by the NSP manager: bake the agent CLI into the session image (issues/2026-11-24-no-cloud-session-guest-has-an-agent-cli-and-no-spec-says-how-one-gets-there.org). Amendment written by the nixos-ci-bare-003 NSP driver; it awaits review. -->

The session image carries the agent CLIs a session can run, installed by
the image build. Each is pinned by version and by the SHA-256 of its
release archive for each image architecture, and the build installs
nothing else. The first and, today, only one is **OpenCode**:

| Agent    | Version (pin) | Archive (x86_64 / aarch64)                                           | Installed as              |
| -------- | ------------- | -------------------------------------------------------------------- | ------------------------- |
| OpenCode | `1.18.31`     | `opencode-linux-x64-baseline.tar.gz` / `opencode-linux-arm64.tar.gz` | `/usr/local/bin/opencode` |

- **Where the pins live.** They are variables of the template
  (`opencode_version`, `opencode_sha256_x86_64`,
  `opencode_sha256_aarch64`), beside its other build inputs, so a one-off
  build can override them with `-var` without editing the template. Each
  must equal the repository's own pin for that version: the
  `opencode-sources` entry of `nix/agent-versions.nix`, whose archives the
  development shell and its tests download. The x86_64 archive is the
  AVX2-free `-baseline` build for that reason.
  `tests/packer-session-image/test_packer_template_validates_offline.py`
  fails when the template's pins differ from that entry.
- **How the build installs them.** `infra/packer/scripts/install-agents.sh`
  runs as root after the session services. For each agent it refuses a
  version that is not a release version (`X.Y.Z`, never `latest`) and a
  missing or malformed checksum for the machine's architecture before it
  downloads anything. It downloads the release archive over HTTPS only
  (redirects included) and checks its SHA-256 **before** unpacking it. It requires the archive to
  hold exactly the agent's executable, and requires `<agent> --version`,
  run from the staging directory with a throwaway home, to print the pinned
  version. Only then does it install the binary as `/usr/local/bin/<agent>`,
  `root:root` `0755`, through a temporary file renamed into place. Any
  failure fails the image build and leaves nothing installed.
  `tests/packer-session-image/test_install_agents.py`
  (`just test-packer-install-agents`) runs the script against local release
  archives: the pin installs, and a wrong checksum, a missing checksum, a
  wrong version, a failed download and a URL that is not HTTPS each fail
  with nothing installed.
- **Why `/usr/local/bin`.** The in-guest executor runs
  `/usr/local/bin/<agent>` when it exists and the session names that agent
  (`resolve_agent_binary` in `crates/ah-cli/src/server/in_vm_local_services.rs`).
  It is also on the enrollment agent's `PATH`
  (`ah-server-enrollment-agent.service`) and in Ubuntu's `sudo`
  `secure_path`, so the `agent` account that `ExecuteAgent` drops to through
  the sudoers bridge runs the same binary.
- **Changing a pin.** Bring the version into `nix/agent-versions.nix` first
  if it is not there (`scripts/update-agent-versions.py` takes the checksums
  from the vendor's release), copy its version and its `linux-x64` and
  `linux-arm64` checksums into the three variables, run
  `just test-packer-session-image` and `just test-packer-install-agents`,
  and build a new image version (§2.1). An image keeps the agents it was
  built with; a session gets a new pin only from an image built after it.
  Adding an agent is the same: a pinned entry in `nix/agent-versions.nix`,
  three variables for it and one `install_pinned_agent` call.

The plain base image of the AWS fallback carries no agent CLI
([Cloud VM Adapters, CVA-AREQ3](Cloud-VM-Adapters.md#running-a-session-on-a-plain-base-instance-cva-areq3)):
its provisioning runs `install-ah.sh` and the session services, not
`install-agents.sh`.

<!-- cspell:ignore buildx -->

### 3.1 Linux image flavors (SC27)

Per SC27, the Linux Layer-2 image ships in **two parallel flavors**.
Both expose the same surface contract (the table above) — operators
pick the flavor that matches their organization's policy.

| Flavor                                               | Source                                                              | Build                                                       | When to pick it                                                                                                                                                                 |
| ---------------------------------------------------- | ------------------------------------------------------------------- | ----------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Family A — `ah-linux-nixos-base`** (NixOS-based)   | This repo's flake; `nixosConfigurations.ah-linux-nixos-base-<arch>` | `nix build` + `nixos-generators --format incus`             | Organizations standardized on Nix/NixOS. Eliminates the cross-store interpreter mismatch SC26 documented (the `pkgs.ah` derivation resolves against the image's own Nix store). |
| **Family B — `ah-linux-ubuntu-base`** (Ubuntu-based) | `packaging/sc27-base-images/ubuntu/Dockerfile`                      | `docker buildx` running `install/install.sh --native --yes` | Organizations on standard distros (Ubuntu, Debian, etc.). The `ah` binary is the static-musl build pulled as `agent-harbor.deb` from `apt.agent-harbor.com`.                    |

Family A's build details + import flow are documented in
[`packaging/sc27-base-images/nixos/README.md`](../packaging/sc27-base-images/nixos/README.md).
Family B's are documented in
[`packaging/sc27-base-images/ubuntu/README.md`](../packaging/sc27-base-images/ubuntu/README.md).

The SC11 Layer-2.5 (`agent-harbor-agents-base`) and Layer-3 project
images compose on top of either flavor — the recipe's `[base]` block
declares which via the `flavor` field (see
[`Project-VM-Recipes.md`](Project-VM-Recipes.md)).

The Linux image is built from one of the upstream cloud-image bases
the cloud expects (Ubuntu 24.04 LTS for AWS/GCP/Azure/OCI/Hetzner/OVH/
DigitalOcean/OpenStack/Nomad; the same image is re-packed as a
KubeVirt container-disk for Kubernetes).

A base image does **not** contain:

- Project-specific toolchains, language runtimes, or pre-warmed
  dependency caches (those are Layer 3, owned by each project).
- Workspace source code or pre-built artifacts (Layer 4 — the per-commit
  starting point).
- Customer secrets, credentials, or per-tenant keys.

### 3.2 Snapshot provider in VM guest images

<!-- cspell:words acltype posixacl -->

<!-- provenance: developer -->

Approved by Zahary Karadjov, 2026-11-21 (D10-a to D10-e, D12, D13, D14, the
macOS guest change and P7 of the G6 v5 draft; P8 decided 2026-11-23, below).

A session in a VM guest takes its branches and snapshots with the guest OS's
configured provider, which `auto` selects
([CLI-FS-Snapshot-Provider-Selection.md § Inside a VM guest](CLI-FS-Snapshot-Provider-Selection.md#inside-a-vm-guest)).
Every VM guest image Agent Harbor publishes therefore ships that provider
installed, configured and running from boot. This applies to every Linux,
Windows and macOS guest image: Family A QEMU, the cloud session images, the
Tart images, the UTM Windows image and the ZFS goldens. It does not apply to
system-container images (Family A Incus, Family B OCI), which have no kernel of
their own.

#### Linux: Btrfs (default) or ZFS

**Btrfs (the default).**

- **Kernel:** the `btrfs` module, built in or loaded at boot.
- **Userland:** `btrfs-progs`.
- **Layout:** `/home/agent` is a Btrfs subvolume. It lives on the image's root
  filesystem when that is Btrfs, otherwise on a Btrfs filesystem of its own (a
  partition or second disk where the image format allows one, or a loop-backed
  file under `/var/lib/ah` with direct I/O). The image does not enable quota
  groups.

**ZFS (supported variant).**

- **Kernel:** an OpenZFS module built for the image's exact kernel, loaded at
  boot, so that `/dev/zfs` exists.
- **Userland:** the `zfs` and `zpool` tools.
- **Layout:** a pool named `ahpool` and a dataset `ahpool/agent` mounted at
  `/home/agent`, with `compression=lz4`, `atime=off`, `xattr=sa`,
  `acltype=posixacl`. The pool is on a second disk where the image format
  allows one, otherwise on a sparse file under `/var/lib/ah`.
- **Memory:** `zfs_arc_max` is capped at a quarter of the guest's memory.
- **NixOS:** the image also sets `networking.hostId`.

**Both.**

- `ah-fs-snapshots-daemon` runs as root at boot and is allowlisted for exactly
  that path: `--allowed-btrfs-path /home/agent`, or
  `--allowed-zfs-dataset ahpool/agent`.
- Its socket is reachable by the session identity `agent` and by `ah-enroll`.
- The Layer-3 and Layer-4 content (project toolchains, the checkout) is
  written under `/home/agent`, so it lands on the snapshot filesystem.
- The FUSE userland and `agentharborfs-daemon` may stay in the image for
  sessions that name an AgentHarborFS provider.

#### Windows: AgentHarborFS over WinFsp

Two Windows guest templates carry it: the UTM Windows arm64 image and a
Windows x64 session-guest image (P7). Both are built in Agent Harbor's own
template layer (`ah-vm-image-templates`), never from the CI runner goldens of
the infrastructure repository, which must not carry WinFsp.

- **WinFsp**, installed machine-wide from its signed MSI at the version, hash
  and publisher that `install/install.ps1` pins, before Agent Harbor.
- **Agent Harbor:** `ah.exe`, `agentharborfs-winfsp-host.exe` and the
  AgentHarborFS interpose shim DLL, from the Windows release.
- **The host at boot:** a Windows service starts `agentharborfs-winfsp-host.exe`
  at the default AgentHarborFS mount point, with the workspace root
  `C:\Users\agent` as its lower layer and a persistent store
  (`--backstore persistent`) under `%ProgramData%\agent-harbor\agentharborfs\store`.
  It joins the mount's shared kill-on-close job, so the mount lives as long as
  the guest and `ah` processes attach to it rather than spawning their own.
- The service restarts the host if it exits. The store reopens at its last
  committed transaction.

#### macOS: AgentHarborFS over FSKit

- **The Agent Harbor app** (the signed Electron bundle) in `/Applications`,
  with its FSKit extension registered (`pluginkit -m -p com.apple.fskit.fsmodule`
  lists it) and enabled. The image build performs the activation steps of
  [`layered-image-architecture.md` § "Headless dev-mode activation"](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md),
  so that no dialog remains at first boot.
- **`ah-fs-snapshots-daemon`** as a LaunchDaemon (root, `RunAtLoad`,
  `KeepAlive`) on `/var/run/agent-harbor/ah-fs-snapshots-daemon`, as
  `ah-fs-snapshots-daemon install` sets it up on a host.
- `agentharborfs-daemon` and the interpose shim may stay in the image for
  sessions that name `agentharborfs-interpose`.
- The image ships no OpenZFS. ZFS on macOS is experimental and hidden
  ([CLI-FS-Snapshot-Provider-Selection.md § Providers](CLI-FS-Snapshot-Provider-Selection.md#providers-supported)).

**P8: activating FSKit with no person present.** Decided 2026-11-23 by
Zahary Karadjov (P8-1): "O1 APPROVED (write the per-user enabled-modules file
at image build), with the loud check that proves a real mount, snapshot and
branch." The Tart template forks cirruslabs' SIP-enabled macOS base. SIP is
not the obstacle: FSKit enablement is a per-user election, and no MDM or
configuration-profile payload covers it. At image build, after installing the
Developer ID-signed app, registering it and restarting `fskitd`, the build
runs `ah system enable-extensions` as `agent`, which writes that user's
enabled-modules file and signals `fskit_agent`. Apple calls the file an
implementation detail, so this step bypasses the consent rather than
performing it, and the rule of
[Packaging.md § PKG-AREQ8](Packaging.md#pkg-areq8-a-fleet-macs-deploy-installs-the-full-end-user-app-activates-every-part-of-it-and-checks-it-statusapproved)
applies: the build names the step, and a step that does not take fails the
build. The loud check runs on every bake: the module is listed and enabled
for `agent`, and a real AgentHarborFS mount, a write, a snapshot and a branch
succeed under `/Users/agent` through `ah-fs-snapshots-daemon`. An image whose
check fails is not published, and the guest does not fall back to interpose.
A golden baked after one enablement, a scripted click of the System Settings
toggle through the hypervisor's screen, and in-guest GUI automation are
follow-ups, taken up only if this route's result calls for them (the
Workspace and Execution Profiles plan, WA3i).

#### The build gate (all three)

The image's `ah health --self-check` runs with the `vm-guest` marker in effect.
It fails the build unless both of these hold:

- `auto` resolves to the OS's configured provider for the session root
  (`/home/agent`, `C:\Users\agent`, `/Users/agent`);
- a branch can be created there, written to, and removed.

An image that fails it is not published.

## 4. Per-cloud distribution

The table below summarizes how the AH-canonical name and family map to
each cloud's native primitives. The "Discovery" column lists how an
adapter resolves `image_ref = "agent-harbor-base-<arch>"` at
`provision` time.

| Cloud        | Storage primitive                                                | Publishing tool                                                                       | Discovery (how adapter resolves `image_ref`)                                                                                                                                                                                                                                                                                                    | Cross-region replication                                                                                  | Sharing                                                                                                                            |
| ------------ | ---------------------------------------------------------------- | ------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------- |
| AWS          | AMI in account `agent-harbor-public`                             | `cloud-publish/aws.sh` (Packer `amazon-ebs`, `infra/packer/aws-session-base.pkr.hcl`) | `DescribeImages --owners self --filters Name=tag-key,Values=ah-name Name=architecture,Values=<ec2 arch>`; select by the `ah-name`, `ah-arch`, `ah-channel` and `ah-version` tags; newest `ah-version` whose `deprecationTime` is not past, unless the version is pinned (§1.1, [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md#base-image-lookup)). | `aws ec2 copy-image` to top-3 regions (us-east-1, us-west-2, eu-central-1) per default; opt-in expansion. | Community AMI (`ModifyImageAttribute --launch-permission Group=all`). No Marketplace listing in Phase 3.                           |
| GCP          | GCE Image in project `agent-harbor-public`                       | `cloud-publish/gcp.sh` (Packer `googlecompute`)                                       | GCE **Image Family** `agent-harbor-base-<arch>` resolves to newest non-deprecated. Adapter passes `--image-family=… --image-project=agent-harbor-public`.                                                                                                                                                                                       | Global by default; GCE handles regional caching transparently.                                            | `roles/compute.imageUser` granted to `allAuthenticatedUsers`.                                                                      |
| Azure        | ACG Image Version under gallery `ahgallery`                      | `cloud-publish/azure.sh` (Packer `azure-arm` → ACG)                                   | ACG version path with `latest`: `/.../galleries/ahgallery/images/agent-harbor-base-<arch>/versions/latest`.                                                                                                                                                                                                                                     | Per-region replica count (default 1 each in 3 regions); ACG replicates on publish.                        | Tenant-public RBAC role; for cross-tenant, Azure Marketplace listing (deferred).                                                   |
| Oracle (OCI) | OCI Image in tenancy `agentharbor`, regional                     | `cloud-publish/oci.sh` (Packer `oracle-oci`)                                          | Tag query: `--lifecycle-state=AVAILABLE --display-name-contains=agent-harbor-base-<arch>`; newest by `time-created`.                                                                                                                                                                                                                            | `oci compute image export` → import per region (top-3).                                                   | `ALL TENANTS` IAM policy; no Marketplace listing in Phase 3.                                                                       |
| Hetzner      | Tenant snapshot (no marketplace; see §6 fallback)                | `cloud-publish/hetzner.sh` (uses `hcloud-upload-image`)                               | Per-tenant snapshot import on first use. Adapter caches a `meta.json` keyed by `<arch>-<version>` and resolves the local snapshot id.                                                                                                                                                                                                           | None native; per-location upload via `hcloud-upload-image --location fsn1,nbg1,hel1`.                     | **Not possible** cross-tenant. Each AH user's account pulls from §6 OCI fallback.                                                  |
| OVH          | Glance image in customer project (OpenStack-based)               | `cloud-publish/ovh.sh` (qcow2 → `image-create`)                                       | OVH-curated catalog has no AH entry; adapter falls back to per-project import (§6 OCI fallback) and caches the resulting Glance UUID.                                                                                                                                                                                                           | Per-region (`GRA`, `SBG`, `WAW`) upload; no global namespace.                                             | Project-private by default; `image add project member` for sharing.                                                                |
| DigitalOcean | DO custom image (account-scoped)                                 | `cloud-publish/do.sh` (URL-based `POST /v2/images`)                                   | `GET /v2/images?type=custom` filtered by `description` containing `agent-harbor-base-<arch>`; newest by `created_at`.                                                                                                                                                                                                                           | `POST /v2/images/{id}/actions {"type":"transfer","region":"…"}` to top-3 regions.                         | Per-account only; Marketplace 1-Click is partner-only. AH publishes a tutorial that points users at §5's `build_image` URL-import. |
| Kubernetes   | OCI container at `ghcr.io/agent-harbor/cloud-vm-base-<arch>`     | `cloud-publish/k8s.sh` (build container-disk image)                                   | KubeVirt `containerDisk` source: `image: ghcr.io/agent-harbor/cloud-vm-base-<arch>:<version>`. CDI handles pull + import.                                                                                                                                                                                                                       | OCI manifest is multi-arch; GHCR is globally CDN-fronted. **No per-region work.**                         | Public GHCR image; no credentials needed for pull.                                                                                 |
| Nomad        | HTTPS artifact at `dist.agent-harbor.com/cloud-vm/<version>/...` | `cloud-publish/nomad.sh` (publish qcow2 + sha256 + cosign sig)                        | Jobspec `artifact { source = "https://…/<version>/agent-harbor-base-<arch>.qcow2" checksum = "sha256:…" }`. Adapter resolves `<version>` once and pins it.                                                                                                                                                                                      | CDN-fronted (Cloudflare R2 / S3). No per-region work.                                                     | Public HTTPS; checksum + cosign verified at fetch.                                                                                 |
| OpenStack    | Glance image in operator project (or per-tenant via §6 fallback) | `cloud-publish/openstack.sh` (Glance v2 upload)                                       | `openstack image list --tag agent-harbor-base-<arch> --tag stable`; newest by `created_at`.                                                                                                                                                                                                                                                     | Per-region Glance upload (operator-defined regions).                                                      | Image visibility `community` (preferred) or `public` per operator policy.                                                          |

**Live-publishing status across all rows above.** No row has shipped
a live publish yet. Each row's `Publishing tool` column describes what
must run on a Linux build host with cloud credentials + access to the
target registry. → See
[Linux-Build-Host-Required-Work.md §5.3](Linux-Build-Host-Required-Work.md)
for the per-cloud acceptance commands (and §5.1 for the
`apt.agent-harbor.com` APT repository that several rows transitively
depend on via the static-musl `ah` binary).

A few notes that did not fit in the table:

- **AWS Marketplace** publishing is _deferred_ to Phase 4. It would
  unlock first-class discoverability but requires an AWS Marketplace
  seller account, listing review, and a recurring publishing pipeline
  that uploads to the marketplace's staging account. Community AMIs
  are sufficient for Phase 3.
- **DO `build_image` URL import**: DigitalOcean's `POST /v2/images`
  with `url` is the cleanest of any cloud — the adapter can publish
  directly from the GHCR-hosted raw `.img` (see §6). This is why DO is
  in the Phase 3 early-implementation order.
- **Hetzner has no cross-tenant sharing.** Every user gets a freshly
  imported snapshot via `hcloud-upload-image` pulling from the OCI
  fallback (§6). The per-user cost is ~€0.001 for the import + the
  usual snapshot per-GB-month fee.

### 4.1 SC13 adapter status

The eight cloud VM adapters that consume the image catalog defined
above shipped in SC13 (commits in this branch's history; the work
landed under the `feat(ah-cloud-vm)` series). Each adapter implements
the `VmOrchestrator` trait and the cloud-specific extension
`CloudOrchestrator` from `crates/ah-cloud-vm/`. The image-lookup
column above is the contract the adapter follows at `provision`
time; the actual image-publishing pipeline (Packer templates, per-
cloud upload scripts in `metacraft/ah-vm-image-templates/`) is still
the Phase-2 CV15 deliverable.

| Cloud                 | Adapter source                           | `VmOrchestrator::id` | Status             |
| --------------------- | ---------------------------------------- | -------------------- | ------------------ |
| AWS                   | `crates/ah-cloud-vm/src/aws.rs`          | `aws-ec2`            | **shipped (SC13)** |
| GCP                   | `crates/ah-cloud-vm/src/gcp.rs`          | `gcp-compute`        | **shipped (SC13)** |
| Azure                 | `crates/ah-cloud-vm/src/azure.rs`        | `azure-vm`           | **shipped (SC13)** |
| Oracle (OCI)          | `crates/ah-cloud-vm/src/oci.rs`          | `oci-compute`        | **shipped (SC13)** |
| Hetzner               | `crates/ah-cloud-vm/src/hetzner.rs`      | `hetzner-cloud`      | **shipped (SC13)** |
| OVH                   | `crates/ah-cloud-vm/src/ovh.rs`          | `ovh-cloud`          | **shipped (SC13)** |
| DigitalOcean          | `crates/ah-cloud-vm/src/digitalocean.rs` | `digitalocean`       | **shipped (SC13)** |
| OpenStack             | `crates/ah-cloud-vm/src/openstack.rs`    | `openstack`          | **shipped (SC13)** |
| Kubernetes (Pod)      | `crates/ah-cloud-vm/src/kubernetes.rs`   | `kube-pod`           | **shipped (SC14)** |
| Kubernetes (KubeVirt) | `crates/ah-cloud-vm/src/kubevirt.rs`     | `kubevirt`           | **shipped (SC14)** |
| Nomad                 | `crates/ah-cloud-vm/src/nomad.rs`        | `nomad-job`          | **shipped (SC14)** |

Each shipped adapter:

- Renders the BI1 `BootstrapPayload` into the platform's natural
  carrier (UserData for AWS / GCP / Azure / OCI / Hetzner / OVH / DO
  / OpenStack) via `ah_cloud_vm::carrier::choose_carrier`.
- Wires `VmOrchestrator::create_vm` to the cloud SDK's
  `RunInstances`-equivalent.
- Supports `VmOrchestrator::start_vm` / `stop_vm` / `delete_vm` /
  `get_vm` / `list_vms`.
- Implements `CloudOrchestrator::create_vm_with_bootstrap` for
  explicit bootstrap injection at create time.
- Carries an in-process `MockServer`-based integration test suite
  that verifies the BI1 wire shape (utf-8 cloud-init or
  base64-encoded per the BI1 spec) and the per-cloud lifecycle
  dispatch.

Live-cloud round-trip tests against real AWS / GCP / Azure / OCI /
Hetzner / DO / OVH accounts are gated behind per-cloud
`live-<cloud>` cargo features and remain out of scope. The
**equivalent end-to-end validation** for SC13 + SC14 ships as the
[SC15 NixOS-in-Incus harness](SC15-NixOS-Incus-E2E.md)
(`tests/sc15-incus/`): each public-cloud
adapter is driven against a wiremock instance running inside the
`mock-cloud` NixOS container, and the SC14 K8s + Nomad adapters
are driven against real k3s (+ KubeVirt operator) and a real
single-server Nomad cluster, also running as NixOS containers.

The GCP and Azure IID enrollment paths shipped alongside the
adapters (commit `feat(ah-cloud-vm,ah-rest-server): GCP + Azure
adapters + IID handlers`); the server-side `EnrollmentService` now
carries `gcp_iid_verifier` and `azure_iid_verifier` `Arc<>`s in
addition to `aws_iid_verifier`. The `iid_oci`,
`k8s_projected_token`, and `nomad_workload_identity` methods still
return `501 method_not_supported`; SC14 ships the K8s/KubeVirt/Nomad
**create-VM** path via static bearer tokens (`KUBE_TOKEN`,
`NOMAD_TOKEN`) while server-side IID verification for the workload
identities those clusters mint is deferred to a follow-up CV
milestone — the bootstrap carrier path is decoupled from the
enrollment verifier, so the adapters work today against any
cluster that accepts the bearer token configured on the host.

### 4.2 SC14 adapter status

SC14 adds three orchestrator backends that live next to the eight
SC13 cloud adapters. Two of them target Kubernetes:

- **`kube-pod`** (`crates/ah-cloud-vm/src/kubernetes.rs`) — posts
  a plain `Pod` whose init container runs
  `ah server bootstrap-from-carrier`, reading the BI1 payload from
  a `Secret` mounted as the `AH_BOOTSTRAP_PAYLOAD_BASE64` env var
  (same env carrier as the SC10 devcontainer path). This is the
  cluster-native equivalent of running a devcontainer in a single
  pod, useful for SC10-style workloads that don't need a true VM.
- **`kubevirt`** (`crates/ah-cloud-vm/src/kubevirt.rs`) — posts a
  `VirtualMachineInstance` under `apis/kubevirt.io/v1`. The
  bootstrap `Secret` is referenced via `cloudInitNoCloud.userDataSecretRef`,
  the canonical KubeVirt cloud-init wire. The container disk image
  is the same `ghcr.io/agent-harbor/cloud-vm-base-<arch>` OCI
  artifact §4 documents for Kubernetes. This path produces a true
  KVM-backed VM, and is the one needed for trace-recording workloads.
- **`nomad-job`** (`crates/ah-cloud-vm/src/nomad.rs`) — registers
  a Nomad job whose Template stanza ships
  `AH_BOOTSTRAP_PAYLOAD_BASE64` into the task environment. The
  `docker`, `qemu`, and `raw_exec` drivers are dispatched by
  `NOMAD_DRIVER`.

Each SC14 adapter is exercised by the same in-process
`MockServer`-driven unit tests pattern the SC13 adapters use, plus
`crates/ah-cli/tests/sc14_kubernetes_nomad_dispatch.rs` for an
end-to-end shape verification at the CLI integration boundary.

Live-cluster round-trip tests (real k3s + KubeVirt; real Nomad
agent) land in the [SC15 NixOS-in-Incus harness](SC15-NixOS-Incus-E2E.md).

## 5. The `build_image` op contract

The adapter protocol's `build_image` op
([Cloud-VM-Adapter-Protocol.md §3.11](Cloud-VM-Adapter-Protocol.md))
is the bridge between the AH-canonical name and a cloud-native id.
Three usage patterns appear:

### 5.1 First-class URL import (DO, AWS via S3-presign, OCI via Object-Storage-import)

The cloud has a native "create-image-from-URL" API.

```jsonc
{
  "op": "build_image",
  "protocol_version": 1,
  "source": {
    "kind": "url",
    "url": "https://ghcr.io/v2/agent-harbor/cloud-vm-base-x86_64/blobs/sha256:abc…",
    "sha256": "abc…"
  },
  "name": "agent-harbor-base-x86_64-2026.06.10",
  "architecture": "x86_64",
  "visibility": "private",
  "replicate_to_regions": ["nyc3", "sfo3", "fra1"]
}
→ {
  "image_id": "<cloud-native id>",
  "replicated_to": ["nyc3", "sfo3", "fra1"],
  "size_gib": 8
}
```

The returned `image_id` is what subsequent `provision` calls reference.
Adapters with `from_url: true` in their capability bits MUST implement
this path; the AH-side publishing pipeline can then drive any user's
account "self-serve".

### 5.2 Per-tenant import via adapter helper (Hetzner, OVH)

The cloud lacks a URL import but offers a snapshot/image API. The
adapter ships an embedded helper (e.g. Hetzner's
`hcloud-upload-image`) that boots a temporary VM, `dd`s the image,
snapshots, and deletes.

The `build_image` request shape is identical; the adapter is
responsible for the multi-step dance internally. The response
`image_id` is the resulting snapshot id (Hetzner) or Glance UUID (OVH).

### 5.3 Pre-published only (GCP family, Azure ACG, K8s, Nomad)

The cloud requires images to live in a curated registry/gallery that
the user does not own. The adapter's `build_image` reports
`code: "not_supported"` and references the §7 publishing pipeline.
`provision` then references the AH-owned public image directly
(`projects/agent-harbor-public/global/images/family/agent-harbor-base-x86_64`
for GCP).

Either way, the **same `image_ref` string** resolves correctly: the
adapter is responsible for translating it. AH never embeds cloud-native
ids in user-facing config or session metadata.

## 6. OCI fallback (the canonical artifact)

The canonical AH base image lives at:

```
ghcr.io/agent-harbor/cloud-vm-base-<arch>:<version>
ghcr.io/agent-harbor/cloud-vm-base-<arch>:stable       # rolling alias
ghcr.io/agent-harbor/cloud-vm-base-<arch>:lts          # rolling alias
```

The OCI artifact contains:

- A `qcow2` blob (`/disk/disk.qcow2`) — the bootable image. This is
  the format KubeVirt's CDI consumes directly via its `registry`
  source, and the format Nomad fetches by HTTPS reference.
- A `raw` blob (`/disk/disk.raw.gz`) — gzip-compressed raw image for
  clouds that prefer raw uploads (Hetzner's `hcloud-upload-image`, OVH
  Glance with `disk_format=raw`).
- An OCI image-manifest annotation `com.agent-harbor.image.contents`
  with a JSON manifest enumerating the components from §3 and their
  versions (the `ah` version, the agentic-toolchain pinned-nixpkgs
  rev, etc.).
- An SBOM blob (CycloneDX) and a cosign signature.

Two roles this plays:

1. **Source for §5.1 URL-import adapters** (DO, AWS Marketplace
   pipeline if/when added) — DO downloads the raw blob directly from
   GHCR's blob CDN.
2. **Source for §5.2 per-tenant import adapters** (Hetzner, OVH) —
   the embedded helper fetches the raw blob and `dd`s it into a
   prepared rescue volume.

For Kubernetes/KubeVirt and Nomad the OCI artifact **is** the
distribution — there is no per-cloud pre-publish step (§4 table).

## 7. Per-cloud publishing pipeline (reference skeleton)

Each cloud has one script under
`metacraft/ah-vm-image-templates/scripts/cloud-publish/<cloud>.sh`. The
common shape:

```bash
#!/usr/bin/env bash
# cloud-publish/<cloud>.sh
set -euo pipefail

AH_VERSION="${AH_VERSION:?must be set}"     # YYYY.MM.DD[.HHMM]
ARCH="${ARCH:?x86_64 or aarch64}"
CHANNEL="${CHANNEL:-stable}"                # edge | stable | lts
REGIONS="${REGIONS:-default}"               # comma-list or "default"
SOURCE_QCOW2="${SOURCE_QCOW2:-out/agent-harbor-base-${ARCH}-${AH_VERSION}.qcow2}"

# 1. Verify the input artifact matches the SBOM
verify_sbom "${SOURCE_QCOW2}" "${SOURCE_QCOW2%.qcow2}.sbom.json"

# 2. Per-cloud upload (idempotent on the AH-canonical name)
publish_to_cloud   # implementation-specific: see metacraft/.../cloud-image-distribution.md

# 3. Update the rolling alias / image family
promote_alias "agent-harbor-base-${ARCH}" "agent-harbor-base-${ARCH}-${AH_VERSION}"

# 4. Deprecate the previous stable, GC anything outside retention
sweep_retention --keep-last 3 --deprecate-after-days 30 --delete-after-days 90

# 5. Emit the result manifest
emit_manifest > "out/${CLOUD}-${ARCH}-${AH_VERSION}.manifest.json"
```

The companion document
[`cloud-image-distribution.md`](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/cloud-image-distribution.md)
fills in the per-cloud bodies, the credential expectations, the CI
matrix, and the local-dev `make cloud-publish CLOUD=…` invocation.

## 8. Multi-region strategy

Default replication target is **the three regions with the highest
documented AH usage per cloud**, per the Phase 1 research:

| Cloud        | Default replication regions                    | Rationale                                       |
| ------------ | ---------------------------------------------- | ----------------------------------------------- |
| AWS          | `us-east-1`, `us-west-2`, `eu-central-1`       | Standard "global default" triplet.              |
| GCP          | (global by default; no work)                   | GCE images are global.                          |
| Azure        | `eastus`, `westeurope`, `southeastasia`        | Standard ACG default.                           |
| Oracle (OCI) | `us-ashburn-1`, `eu-frankfurt-1`, `ap-tokyo-1` | Free-tier defaults map here.                    |
| Hetzner      | `fsn1`, `nbg1`, `hel1`                         | All EU; covers Hetzner's footprint.             |
| OVH          | `GRA`, `SBG`, `WAW`                            | Mirrors OVH's primary EU regions.               |
| DigitalOcean | `nyc3`, `sfo3`, `fra1`                         | DO's three load-balanced regions.               |
| Kubernetes   | (global via GHCR CDN; no work)                 | OCI registry.                                   |
| Nomad        | (global via CDN; no work)                      | HTTPS artifact.                                 |
| OpenStack    | (operator-defined; pipeline arg)               | Operators pass `--regions=region-1,region-2,…`. |

Opt-in expansion is via the release-config flag
`extra_regions: [...]` in `cloud-publish/release-config.yaml`. Cost
implications surface in §9.

## 9. Cost accounting

Image storage is billed per-GB-per-month per region by every paid
cloud. Approximate figures (USD, 2026-Q2 list prices; cross-checked
against the Phase 1 research docs):

| Cloud        | Storage rate                    | 8 GiB × 3 regions × 1 month  |
| ------------ | ------------------------------- | ---------------------------- |
| AWS AMI      | ~$0.05/GB-mo per region         | ~$1.20/mo                    |
| GCP Image    | ~$0.02/GB-mo (global)           | ~$0.16/mo                    |
| Azure ACG    | ~$0.05/GB-mo per region replica | ~$1.20/mo                    |
| Oracle OCI   | ~$0.0255/GB-mo per region       | ~$0.61/mo                    |
| Hetzner      | ~€0.01/GB-mo per snapshot       | ~€0.08/mo (per user account) |
| OVH (Glance) | ~€0.01/GB-mo per project        | ~€0.08/mo (per project)      |
| DigitalOcean | ~$0.05/GB-mo per region         | ~$1.20/mo (per account)      |
| Kubernetes   | $0 (free public GHCR)           | $0                           |
| Nomad        | CDN egress only                 | depends on pull volume       |
| OpenStack    | Operator-defined                | n/a                          |

AH reports the **AH-side aggregate storage cost** (the cost it pays
to maintain its public base images) in
`docs/cloud-publish/cost-report.md`, regenerated on every release. The
per-tenant cost (Hetzner per-account snapshot, DO per-account image,
per-tenant Glance) is **reported back to the user via the adapter
`probe` op's `is_authoritative_cost` field** — adapters that know the
per-account image cost surface it; adapters that do not report
`unknown` and let the user check the cloud bill.

`provision`-time cost responses ([Cloud-VM-Adapter-Protocol.md
§4.3](Cloud-VM-Adapter-Protocol.md)) already cover the per-VM compute
cost. Image storage is a _background_ cost — AH's daemon emits a
once-per-month "image-storage-cost" notification with the latest
figure rather than including it in every `provision` response.

## 10. Future work

Out of scope for CV15 but referenced here so Phase 4+ planners know
where to slot the work:

- **Per-PR test images.** Build an image from every PR branch and tag
  it `pr-<N>`; auto-GC on PR close. Off by default; opt-in per
  contributor.
- **Image signing and provenance.** SLSA-level-3 provenance for every
  published image; cosign signatures already shipped; SBOM generation
  is the gate. The AH `release-pipeline` repo owns the keys.
- **Base-image content attestation.** Have the in-VM enrollment-daemon verify
  the running image's `/etc/agent-harbor/base-manifest.json` matches
  the cloud-side manifest before any session starts; refuse to attach
  if tampered.
- **AWS Marketplace listing.** Requires a Marketplace seller account;
  schedule once a maintainer has one.
- **Azure Marketplace listing.** Similar to AWS; defer pending demand.
- **macOS in the cloud.** Today's `ah-macos-tahoe` image is a
  local-Tart artifact only. Phase 5 may add Anka Build Cloud or
  MacStadium adapters that consume the same Layer-2 macOS image.

## See also

- [Cloud-VM-Adapters.md](Cloud-VM-Adapters.md) — the umbrella campaign.
- [Cloud-VM-Adapter-Protocol.md](Cloud-VM-Adapter-Protocol.md) §3.11
  (`build_image`) and §4 (capabilities).
- [`metacraft/ah-vm-image-templates/docs/layered-image-architecture.md`](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/layered-image-architecture.md)
  — the four-layer image taxonomy that gives this document its
  "Layer 2" definition.
- [`metacraft/ah-vm-image-templates/docs/cloud-image-distribution.md`](https://github.com/metacraft-labs/ah-vm-image-templates/blob/main/docs/cloud-image-distribution.md)
  — the metacraft-side publishing pipeline.
- Phase 1 research at `docs/research/Cloud-VM-*.md`, especially each
  doc's §2 "Image build + distribution" section.
