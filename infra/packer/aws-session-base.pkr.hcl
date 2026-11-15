# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only
#
# Packer template: the Agent Harbor session base AMI for AWS.
#
# Builds an EBS-backed AMI from Canonical's Ubuntu 24.04 LTS image with:
#   - the `ah` CLI (/usr/bin/ah),
#   - the first-boot bootstrap unit (ah-bootstrap-from-carrier.service), which
#     reads the BI1 bootstrap payload the AWS launcher puts in the instance's
#     user data,
#   - the enrollment agent (ah-server-enrollment-agent.service), which enrolls
#     the instance with the server and runs its sessions,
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

variable "ami_regions" {
  type        = list(string)
  default     = []
  description = "Regions to copy the finished AMI to."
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
  ah_image_tags = {
    "Name"       = local.image_name
    "ah-name"    = local.family_name
    "ah-arch"    = var.arch
    "ah-channel" = var.channel
    "ah-version" = var.ah_version
  }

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
  run_tags = {
    "Name"           = "packer-${local.image_name}"
    "ah-image-build" = local.image_name
  }
}

# ---------------------------------------------------------------------------
# Build
# ---------------------------------------------------------------------------

build {
  name    = "agent-harbor-session-base"
  sources = ["source.amazon-ebs.session-base"]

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
    execute_command = "sudo -E bash '{{ .Path }}'"
  }

  # --- Session services: accounts, sudoers bridge, bootstrap unit, enrollment agent ---
  provisioner "shell" {
    inline = [
      "sudo bash /tmp/ah-session-services/install-ah-session-services.sh /tmp/ah-session-services",
      "rm -rf /tmp/ah-session-services",
    ]
  }

  # --- Harden SSH ---
  provisioner "shell" {
    script          = "${path.root}/scripts/harden-ssh.sh"
    execute_command = "sudo -E bash '{{ .Path }}'"
  }

  # --- Cleanup (EBS snapshots are sparse, so free space is not zeroed; the
  # build's SSH key is removed from the ubuntu account) ---
  provisioner "shell" {
    script           = "${path.root}/scripts/cleanup.sh"
    environment_vars = ["AH_SKIP_ZERO_FREE=1", "AH_BUILD_SSH_USER=ubuntu"]
    execute_command  = "sudo -E bash '{{ .Path }}'"
  }

  post-processor "manifest" {
    output     = "aws-session-base-manifest.json"
    strip_path = true
    custom_data = {
      ah_name    = local.family_name
      ah_arch    = var.arch
      ah_channel = var.channel
      ah_version = var.ah_version
    }
  }
}
