# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Packer template: the Agent Harbor session base AMI for AWS.
#
# Builds an EBS-backed AMI from Canonical's Ubuntu 24.04 LTS image with:
#   - the `ah` CLI (/usr/bin/ah),
#   - the IMDS firewall (ah-imds-firewall.service running
#     install-imds-firewall.sh), which rejects the instance metadata service
#     for every account but root and ah-enroll; the enrollment agent is bound
#     to it and verifies it before it starts, so no session runs without it,
#   - the first-boot bootstrap unit (ah-bootstrap-from-carrier.service), which
#     reads the BI1 bootstrap payload the AWS launcher puts in the instance's
#     user data,
#   - the enrollment agent (ah-server-enrollment-agent.service), which enrolls
#     the instance with the server and runs its sessions,
#   - the agent CLIs a session runs, pinned by version and SHA-256
#     (scripts/install-agents.sh; today OpenCode, as /usr/local/bin/opencode),
#   - SSH hardened, cloud-init state, host keys and logs removed.
# The provisioning steps are the scripts that provision every Ubuntu session
# guest (the Family B OCI image, and the local VM the NSP10 test builds), so
# the AMI cannot drift from what is tested locally.
#
# The AMI carries the tags the AWS launcher selects images by
# (specs/Cloud-VM-Base-Images.md §4, crates/ah-cloud-vm/src/aws_images.rs):
#   ah-name     agent-harbor-base-<arch>
#   ah-arch     <arch>                    (x86_64 or aarch64)
#   ah-channel  edge | stable | lts
#   ah-version  YYYY.MM.DD[.HHMM]
#
# Usage:
#   packer init     aws-session-base.pkr.hcl
#   packer validate -var ah_version=2026.11.15 aws-session-base.pkr.hcl
#   packer build    -var ah_version=2026.11.15 -var arch=x86_64 aws-session-base.pkr.hcl
#
#   # With a tag on everything the build creates, for a teardown to select by:
#   packer build -var ah_version=2026.11.15 -var 'extra_tags={"ah:run"="nsp11-2026-11-24"}' aws-session-base.pkr.hcl
#
#   # From a specific build of `ah` (a static Linux binary on the build host):
#   packer build -var ah_version=2026.11.15 -var ah_binary=/path/to/ah aws-session-base.pkr.hcl
#
# Building creates an EC2 instance and an AMI in the account the AWS
# credentials name, which costs money; `packer validate` does not. The
# template validates offline with tests/packer-session-image/run.sh.
#
# References:
#   - Amazon EBS builder: https://developer.hashicorp.com/packer/integrations/hashicorp/amazon/latest/components/builder/ebs
#   - Ubuntu on AWS (Canonical's owner id 099720109477): https://documentation.ubuntu.com/aws/en/latest/aws-how-to/instances/find-ubuntu-images/

packer {
  required_plugins {
    amazon = {
      version = ">= 1.8.0"
      source  = "github.com/hashicorp/amazon"
    }
  }
}

# ---------------------------------------------------------------------------
# Variables
# ---------------------------------------------------------------------------

variable "arch" {
  type        = string
  default     = "x86_64"
  description = "Image architecture, in Agent Harbor's vocabulary: x86_64 or aarch64."

  validation {
    condition     = contains(["x86_64", "aarch64"], var.arch)
    error_message = "The arch variable must be x86_64 or aarch64."
  }
}

variable "channel" {
  type        = string
  default     = "edge"
  description = "Promotion channel the image is published to (Cloud-VM-Base-Images.md §2.2). Images start on edge; stable and lts are promotions."

  validation {
    condition     = contains(["edge", "stable", "lts"], var.channel)
    error_message = "The channel variable must be edge, stable or lts."
  }
}

variable "ah_version" {
  type        = string
  description = "Image version, YYYY.MM.DD[.HHMM] (Cloud-VM-Base-Images.md §1). It names the image only: without ah_binary, install-ah.sh installs whatever the release channel's install script serves (it does not pass this version on)."

  validation {
    condition     = can(regex("^[0-9]{4}\\.[0-9]{2}\\.[0-9]{2}(\\.[0-9]{4})?$", var.ah_version))
    error_message = "The ah_version variable must be of the form YYYY.MM.DD or YYYY.MM.DD.HHMM."
  }
}

variable "ah_binary" {
  type        = string
  default     = ""
  description = "Path on the build host of a static Linux `ah` binary to install instead of running the install script. Empty: the install script installs ah_version from the release channel."
}

variable "region" {
  type        = string
  default     = "us-east-1"
  description = "Region the AMI is built in. Copying to further regions is the publishing pipeline's job (Cloud-VM-Base-Images.md §8)."
}

variable "instance_type" {
  type        = string
  default     = ""
  description = "Build instance type. Empty: t3.small for x86_64, t4g.small for aarch64."
}

variable "root_volume_size_gb" {
  type        = number
  default     = 16
  description = "Root volume size of the build instance and of the AMI, in GiB."
}

variable "subnet_id" {
  type        = string
  default     = ""
  description = "Subnet the build instance runs in. Empty: the default VPC's."
}

variable "extra_tags" {
  type        = map(string)
  default     = {}
  description = "Further tags for everything the build creates: the builder instance, its volume, temporary key pair and security group, the AMI and its snapshots (e.g. a run tag a teardown selects by). They cannot replace Name or an ah-* tag."

  validation {
    condition     = alltrue([for k in keys(var.extra_tags) : !can(regex("^(ah-|Name$)", k))])
    error_message = "The extra_tags variable cannot set Name or a tag starting with ah-."
  }
}

variable "ami_regions" {
  type        = list(string)
  default     = []
  description = "Regions to copy the finished AMI to."
}

# --- Agent CLI pins (specs/Cloud-VM-Base-Images.md §3.0, "Agent CLIs") ---
#
# Each agent the image carries is pinned by version and by the SHA-256 of its
# release archive for each architecture; scripts/install-agents.sh refuses
# to install anything else. The pins are Packer variables, beside the
# template's other build inputs, so a one-off build can override them
# (-var opencode_version=... with both checksums) without editing the file.
#
# They must equal an entry of the repository's agent pins
# (nix/agent-versions.nix, `opencode-sources`), the archives the dev shell and
# its tests use: tests/packer-session-image/test_packer_template_validates_offline.py
# fails otherwise. To move a pin: refresh nix/agent-versions.nix
# (scripts/update-agent-versions.py) if the version is not there yet, copy
# its version and its linux-x64 and linux-arm64 sha256 here, and run
# `just test-packer-session-image` and `just test-packer-install-agents`.

variable "opencode_version" {
  type        = string
  default     = "1.18.31"
  description = "OpenCode release baked into the image (/usr/local/bin/opencode)."

  validation {
    condition     = can(regex("^[0-9]+\\.[0-9]+\\.[0-9]+$", var.opencode_version))
    error_message = "The opencode_version variable must be a release version X.Y.Z."
  }
}

variable "opencode_sha256_x86_64" {
  type        = string
  default     = "b283e8dbe9e6fc224bb4b79992ce3bd2174b8b7b0c3e7d1b4e6024a1d11edc84"
  description = "SHA-256 of opencode-linux-x64-baseline.tar.gz of opencode_version."

  validation {
    condition     = can(regex("^[0-9a-f]{64}$", var.opencode_sha256_x86_64))
    error_message = "The opencode_sha256_x86_64 variable must be a SHA-256 (64 lowercase hex digits)."
  }
}

variable "opencode_sha256_aarch64" {
  type        = string
  default     = "d4e332f46b227448582c0d9fc75f6f826dfe95c9f751bc2011fc4d937a042be6"
  description = "SHA-256 of opencode-linux-arm64.tar.gz of opencode_version."

  validation {
    condition     = can(regex("^[0-9a-f]{64}$", var.opencode_sha256_aarch64))
    error_message = "The opencode_sha256_aarch64 variable must be a SHA-256 (64 lowercase hex digits)."
  }
}

# ---------------------------------------------------------------------------
# Locals
# ---------------------------------------------------------------------------

locals {
  # EC2's and Ubuntu's names for the architecture.
  ec2_arch    = var.arch == "aarch64" ? "arm64" : "x86_64"
  ubuntu_arch = var.arch == "aarch64" ? "arm64" : "amd64"

  family_name = "agent-harbor-base-${var.arch}"
  image_name  = "${local.family_name}-${var.ah_version}"

  # The tags the AWS launcher selects the image by. Kept in one map, applied
  # to the AMI and its snapshots alike, so the image cannot be published with
  # one of them missing (tests/packer-session-image/run.sh asserts each).
  ah_image_tags = merge(var.extra_tags, {
    "Name"       = local.image_name
    "ah-name"    = local.family_name
    "ah-arch"    = var.arch
    "ah-channel" = var.channel
    "ah-version" = var.ah_version
  })

  # The builder's own resources: the instance, its temporary key pair and
  # security group (run_tags), and its volumes (run_volume_tags).
  build_tags = merge(var.extra_tags, {
    "Name"           = "packer-${local.image_name}"
    "ah-image-build" = local.image_name
  })

  instance_type = var.instance_type != "" ? var.instance_type : (var.arch == "aarch64" ? "t4g.small" : "t3.small")

  # The repository's provisioning sources, shared with the other Ubuntu
  # session guests.
  session_services_dir = "${path.root}/../../packaging/sc27-base-images/ubuntu"
}

# ---------------------------------------------------------------------------
# Source: Amazon EBS builder
# ---------------------------------------------------------------------------

source "amazon-ebs" "session-base" {
  region        = var.region
  instance_type = local.instance_type
  subnet_id     = var.subnet_id != "" ? var.subnet_id : null
  ami_name      = local.image_name
  ami_regions   = var.ami_regions

  ami_description = "Agent Harbor session base image ${var.ah_version} (${var.arch}, ${var.channel})"

  # Canonical's current Ubuntu 24.04 LTS server image for the architecture.
  source_ami_filter {
    filters = {
      name                = "ubuntu/images/hvm-ssd-gp3/ubuntu-noble-24.04-${local.ubuntu_arch}-server-*"
      architecture        = local.ec2_arch
      root-device-type    = "ebs"
      virtualization-type = "hvm"
    }
    owners      = ["099720109477"]
    most_recent = true
  }

  launch_block_device_mappings {
    device_name           = "/dev/sda1"
    volume_size           = var.root_volume_size_gb
    volume_type           = "gp3"
    delete_on_termination = true
  }

  # The build instance itself uses IMDSv2 only, as session instances do.
  metadata_options {
    http_endpoint               = "enabled"
    http_tokens                 = "required"
    http_put_response_hop_limit = 1
  }

  ssh_username = "ubuntu"

  tags          = local.ah_image_tags
  snapshot_tags = local.ah_image_tags

  run_tags        = local.build_tags
  run_volume_tags = local.build_tags
}

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------

build {
  name    = "agent-harbor-session-base"
  sources = ["source.amazon-ebs.session-base"]

  # Every script provisioner runs as root through `sudo -E`, and its
  # execute_command starts with {{ .Vars }}: Packer passes a provisioner's
  # environment_vars to the script only through that placeholder (the shell
  # provisioner's default command is `chmod +x {{.Path}}; {{.Vars}} {{.Path}}`,
  # https://developer.hashicorp.com/packer/docs/provisioners/shell#execute_command),
  # so a command without it runs the script with none of them set.

  # cloud-init must finish before packages are touched.
  provisioner "shell" {
    inline = ["sudo cloud-init status --wait || true"]
  }

  # The unit files and the shared provisioning script.
  provisioner "shell" {
    inline = ["mkdir -p /tmp/ah-session-services"]
  }
  provisioner "file" {
    sources = [
      "${local.session_services_dir}/install-ah-session-services.sh",
      "${local.session_services_dir}/install-imds-firewall.sh",
      "${local.session_services_dir}/ah-imds-firewall.service",
      "${local.session_services_dir}/ah-server-enrollment-agent.service",
      "${local.session_services_dir}/ah-bootstrap-from-carrier.service",
    ]
    destination = "/tmp/ah-session-services/"
  }

  # A specific `ah` build, when one is given. Packer cannot skip a
  # provisioner by a variable, so without one a placeholder (the script
  # above) is uploaded instead, install-ah.sh is told no binary was given,
  # and the placeholder is removed with the directory.
  provisioner "file" {
    source      = var.ah_binary != "" ? var.ah_binary : "${local.session_services_dir}/install-ah-session-services.sh"
    destination = "/tmp/ah-session-services/ah"
  }

  # --- Install Agent Harbor ---
  provisioner "shell" {
    script = "${path.root}/scripts/install-ah.sh"
    environment_vars = [
      "AH_VERSION=${var.ah_version}",
      "AH_INSTALL_FLAGS=--native --yes",
      "AH_BINARY=${var.ah_binary != "" ? "/tmp/ah-session-services/ah" : ""}",
    ]
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Session services: accounts, sudoers bridge, IMDS firewall, bootstrap unit, enrollment agent ---
  provisioner "shell" {
    inline = [
      "sudo bash /tmp/ah-session-services/install-ah-session-services.sh /tmp/ah-session-services",
      "rm -rf /tmp/ah-session-services",
    ]
  }

  # --- Agent CLIs: the pinned, checksummed agents, in /usr/local/bin ---
  provisioner "shell" {
    script = "${path.root}/scripts/install-agents.sh"
    environment_vars = [
      "AH_OPENCODE_VERSION=${var.opencode_version}",
      "AH_OPENCODE_SHA256_X86_64=${var.opencode_sha256_x86_64}",
      "AH_OPENCODE_SHA256_AARCH64=${var.opencode_sha256_aarch64}",
    ]
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Harden SSH ---
  provisioner "shell" {
    script          = "${path.root}/scripts/harden-ssh.sh"
    execute_command = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  # --- Cleanup (EBS snapshots are sparse, so free space is not zeroed; the
  # build's SSH key is removed from the ubuntu account) ---
  provisioner "shell" {
    script           = "${path.root}/scripts/cleanup.sh"
    environment_vars = ["AH_SKIP_ZERO_FREE=1", "AH_BUILD_SSH_USER=ubuntu"]
    execute_command  = "{{ .Vars }} sudo -E bash '{{ .Path }}'"
  }

  post-processor "manifest" {
    output     = "aws-session-base-manifest.json"
    strip_path = true
    custom_data = {
      ah_name    = local.family_name
      ah_arch    = var.arch
      ah_channel = var.channel
      ah_version = var.ah_version
      opencode   = var.opencode_version
    }
  }
}
