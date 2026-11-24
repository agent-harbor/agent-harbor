# Copyright 2026 Schelling Point Labs Inc
# SPDX-License-Identifier: AGPL-3.0-only

# Agent Harbor OSS fleet hub 1-Click Droplet image for the DigitalOcean
# Marketplace (specs/One-Click-Cloud-Launchers.md, "Provider-Specific 1-Click
# Launchers", section 5). Build with:
#
#   packer init  packaging/cloud-launchers/digitalocean
#   packer build -var hub_package_url=... -var hub_package_sha256=... \
#                packaging/cloud-launchers/digitalocean
#
# with DIGITALOCEAN_TOKEN (or -var do_token=...) set. The image holds the hub
# package, ah-hub-volume-mount.service (which attaches, formats when blank and
# mounts the Block Storage volume at /var/lib/ah on every boot) and the SSH
# MOTD that walks the operator through claiming the hub. A Droplet created
# from it is configured by its first-boot user data
# (terraform/digitalocean/user-data.yaml.tftpl).

packer {
  required_plugins {
    digitalocean = {
      source  = "github.com/digitalocean/digitalocean"
      # Exactly one release (pinned 2026-11-21: v1.4.2, the newest, the one
      # `packer validate` accepted). `packer init` checks the downloaded zip
      # against the release's SHA256SUMS; validate-offline.sh additionally pins
      # the SHA-256 of the installed plugin binary. Moving this pin means
      # updating both, see the comment above packer_validate in that script.
      version = "= 1.4.2"
    }
  }
}

variable "do_token" {
  type      = string
  default   = env("DIGITALOCEAN_TOKEN")
  sensitive = true
}

variable "region" {
  type    = string
  default = "nyc3"
}

variable "size" {
  type        = string
  default     = "s-2vcpu-4gb"
  description = "Build Droplet size. Droplets (and so this image) are x86_64 only."
}

variable "base_image" {
  type        = string
  default     = "ubuntu-24-04-x64"
  description = "Base image the Marketplace accepts (an Ubuntu LTS or Debian stable)."
}

variable "image_version" {
  type    = string
  default = "dev"
}

variable "hub_package_url" {
  type        = string
  description = "URL of the agent-harbor .deb of a release (there is no default: an image is built from a release on purpose)."
}

variable "hub_package_sha256" {
  type        = string
  description = "SHA-256 of that package; the build fails when the download differs."
}

source "digitalocean" "oss_hub" {
  api_token     = var.do_token
  image         = var.base_image
  region        = var.region
  size          = var.size
  ssh_username  = "root"
  snapshot_name = "agent-harbor-oss-hub-${var.image_version}"
  # A snapshot is available in the regions Terraform launches into; the
  # Marketplace listing copies it to every region.
  snapshot_regions = [var.region]
  tags             = ["agent-harbor-image-build"]
}

build {
  sources = ["source.digitalocean.oss_hub"]

  # The mount script and unit are the ones the launchers embed in their
  # first-boot cloud-config (the validation test keeps them identical).
  provisioner "file" {
    source      = "${path.root}/../common/ah-hub-volume-mount.sh"
    destination = "/tmp/ah-hub-volume-mount.sh"
  }
  provisioner "file" {
    source      = "${path.root}/../common/ah-hub-volume-mount.service"
    destination = "/tmp/ah-hub-volume-mount.service"
  }
  provisioner "file" {
    source      = "${path.root}/motd/99-agent-harbor-hub"
    destination = "/tmp/99-agent-harbor-hub"
  }
  provisioner "file" {
    source      = "${path.root}/motd/ah-hub-onboarding.sh"
    destination = "/tmp/ah-hub-onboarding.sh"
  }

  provisioner "shell" {
    environment_vars = [
      "DEBIAN_FRONTEND=noninteractive",
      "HUB_PACKAGE_URL=${var.hub_package_url}",
      "HUB_PACKAGE_SHA256=${var.hub_package_sha256}",
    ]
    inline = [
      "set -eu",
      "apt-get update -y",
      "apt-get upgrade -y",
      "apt-get install -y --no-install-recommends curl ca-certificates e2fsprogs util-linux",
      # The package, verified against the pinned digest before it is installed.
      "curl -fsSL -o /tmp/agent-harbor.deb \"$HUB_PACKAGE_URL\"",
      "echo \"$HUB_PACKAGE_SHA256  /tmp/agent-harbor.deb\" | sha256sum -c -",
      "apt-get install -y /tmp/agent-harbor.deb",
      # Volume mount: DigitalOcean links a volume as scsi-0DO_Volume_<name>.
      "install -d -m 0755 /etc/ah",
      "install -m 0755 /tmp/ah-hub-volume-mount.sh /etc/ah/ah-hub-volume-mount.sh",
      "sed 's|@VOLUME_GLOB@|/dev/disk/by-id/scsi-0DO_Volume_*|' /tmp/ah-hub-volume-mount.service > /etc/systemd/system/ah-hub-volume-mount.service",
      "systemctl enable ah-hub-volume-mount.service",
      # SSH onboarding.
      "install -m 0755 /tmp/99-agent-harbor-hub /etc/update-motd.d/99-agent-harbor-hub",
      "install -m 0644 /tmp/ah-hub-onboarding.sh /etc/profile.d/ah-hub-onboarding.sh",
      # Marketplace hygiene: no keys, logs or state of the build Droplet.
      "apt-get autoremove -y && apt-get clean",
      "rm -rf /var/lib/apt/lists/* /tmp/* /root/.bash_history",
      "rm -f /root/.ssh/authorized_keys /etc/ssh/ssh_host_*",
      "cloud-init clean --logs --seed",
      "sync",
    ]
  }
}
